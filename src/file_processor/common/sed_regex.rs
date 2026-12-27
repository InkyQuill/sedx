//! Regex history and byte-oriented BRE and ERE execution.
use super::{Origins, ScriptCache};
use crate::command::{AddressOccurrence, AddressPattern, SubstitutionFlags};
use anyhow::{Result, ensure};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::{Arc, Mutex};

#[cfg(all(target_os = "linux", target_env = "gnu"))]
use super::locale_regex::LocaleRegex as Backend;

pub(super) type Captures = [Option<Range<usize>>; 10];

#[derive(Debug)]
pub(crate) struct MissingPreviousRegex;

impl std::fmt::Display for MissingPreviousRegex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no previous regular expression")
    }
}

impl std::error::Error for MissingPreviousRegex {}

// The cycle and origin model stores strings. One scalar per byte makes
// concatenation and LF splitting lossless even across partial UTF-8 edits.
// This representation must never be passed to a regex engine.
pub(crate) fn store(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

pub(crate) fn bytes(text: &str) -> Vec<u8> {
    text.chars().map(|ch| ch as u8).collect()
}

fn fill_search_buffer(buffer: &mut Vec<u8>, text: &str) {
    // The native regex engine appends a temporary NUL terminator.
    buffer.clear();
    buffer.reserve(text.len() + 1);
    if text.is_ascii() {
        buffer.extend_from_slice(text.as_bytes());
    } else {
        buffer.extend(text.chars().map(|ch| ch as u8));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextKind {
    Pattern,
    Replacement,
    Literal,
    Command,
    Append,
}

pub(crate) fn normalize(source: &str, kind: TextKind) -> Result<Vec<u8>> {
    let literal = matches!(
        kind,
        TextKind::Literal | TextKind::Command | TextKind::Append
    );
    let mut input = source
        .bytes()
        .chain((kind == TextKind::Append).then_some(b'\n'))
        .peekable();
    let mut out = Vec::with_capacity(source.len());
    while let Some(ch) = input.next() {
        if ch != b'\\' {
            out.push(ch);
            continue;
        }
        let Some(escape) = input.next() else {
            if kind != TextKind::Command {
                out.push(ch);
            }
            break;
        };
        let byte = match escape {
            b'a' => 7,
            b'f' => 12,
            b'n' | b'\n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            b'c' if input.peek().is_some() => {
                let control = input.next().unwrap();
                if control == b'\\' {
                    ensure!(
                        input.next() == Some(b'\\'),
                        "recursive escaping after \\c not allowed"
                    );
                }
                control.to_ascii_uppercase() ^ 64
            }
            b'c' if literal => continue,
            b'c' => b'\\',
            b'x' | b'd' | b'o' => {
                let base = match escape {
                    b'x' => 16,
                    b'o' => 8,
                    _ => 10,
                };
                let mut value = None;
                for _ in 0..if base == 16 { 2 } else { 3 } {
                    let Some(digit) = input.peek().and_then(|b| char::from(*b).to_digit(base))
                    else {
                        break;
                    };
                    input.next();
                    value = Some(value.unwrap_or(0) * base + digit);
                }
                let byte = value.map_or(escape, |n| n as u8);
                if kind == TextKind::Replacement && matches!(byte, b'&' | b'\\') {
                    out.push(b'\\');
                }
                byte
            }
            _ => {
                if !literal {
                    out.push(b'\\');
                }
                escape
            }
        };
        out.push(byte);
    }
    Ok(out)
}

#[derive(Default)]
pub(super) struct Engine {
    state: Mutex<State>,
    previous: PreviousRegex,
    shared_history: bool,
}

/// Regex history for one script execution.
#[derive(Clone, Default)]
pub struct PreviousRegex(Arc<Mutex<History>>);

#[derive(Default)]
struct History {
    last: Option<Selected>,
    modern: Option<Arc<regex::Regex>>,
    prepared_addresses: HashSet<AddressOccurrence>,
    registers: usize,
}

struct Selected {
    source: Arc<str>,
    flags: PatternFlags,
    address: Option<AddressOccurrence>,
}

impl PreviousRegex {
    fn lock(&self) -> std::sync::MutexGuard<'_, History> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[derive(Default)]
struct State {
    patterns: Patterns,
    replacements: ScriptCache<Replacement>,
    input: Vec<u8>,
    error: Option<anyhow::Error>,
}

struct Compiled {
    source: Arc<str>,
    regex: Backend,
    anchor_only: bool,
}

#[derive(Clone, Copy)]
struct PatternFlags {
    insensitive: bool,
    multiline: bool,
}

#[derive(Default)]
struct Patterns([ScriptCache<Compiled>; 4]);

impl Patterns {
    fn compile(&mut self, source: &str, flags: PatternFlags, extended: bool) -> Result<&Compiled> {
        let index = usize::from(flags.insensitive) + 2 * usize::from(flags.multiline);
        self.0[index].get_or_prepare(source, |key| {
            let pattern = normalize(source, TextKind::Pattern)?;
            let regex = Backend::new(&pattern, extended, flags.insensitive, flags.multiline)?;
            Ok(Compiled {
                source: Arc::clone(key),
                regex,
                anchor_only: matches!(pattern.as_slice(), b"^" | b"$"),
            })
        })
    }

    fn select(
        &mut self,
        history: &mut History,
        source: &str,
        flags: PatternFlags,
        address: Option<AddressOccurrence>,
        extended: bool,
    ) -> Result<(&Compiled, Option<AddressOccurrence>)> {
        if source.is_empty() {
            let previous = history.last.as_ref().ok_or(MissingPreviousRegex)?;
            return Ok((
                self.compile(&previous.source, previous.flags, extended)?,
                previous.address,
            ));
        }
        let compiled = self.compile(source, flags, extended);
        // Each compiled source belongs to one flag combination. Reuse its
        // allocation, but always record the current address occurrence.
        if let (Ok(current), Some(last)) = (&compiled, &mut history.last)
            && Arc::ptr_eq(&last.source, &current.source)
        {
            last.address = address;
            return Ok((current, address));
        }
        history.last = Some(Selected {
            source: compiled
                .as_ref()
                .map_or_else(|_| Arc::from(source), |compiled| compiled.source.clone()),
            flags,
            address,
        });
        Ok((compiled?, address))
    }
}

fn cached_replacement<'a>(
    cache: &'a mut ScriptCache<Replacement>,
    text: &str,
) -> Result<&'a Replacement> {
    cache.get_or_prepare(text, |_| {
        Ok(Replacement::parse(&normalize(text, TextKind::Replacement)?))
    })
}

impl Engine {
    pub(super) fn with_previous(previous: PreviousRegex) -> Self {
        Self {
            previous,
            shared_history: true,
            ..Self::default()
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn reset(&self) {
        let mut state = self.state();
        if !self.shared_history {
            *self.previous.lock() = History::default();
        }
        state.error = None;
    }

    pub(super) fn previous_modern_pattern(&self) -> Result<Arc<regex::Regex>> {
        self.previous
            .lock()
            .modern
            .clone()
            .ok_or_else(|| MissingPreviousRegex.into())
    }

    pub(super) fn remember_modern_pattern(&self, regex: &Arc<regex::Regex>) {
        let mut history = self.previous.lock();
        if !history
            .modern
            .as_ref()
            .is_some_and(|last| Arc::ptr_eq(last, regex))
        {
            history.modern = Some(Arc::clone(regex));
        }
    }

    pub(super) fn check(&self) -> Result<()> {
        self.state().error.take().map_or(Ok(()), Err)
    }

    pub(super) fn validate(
        &self,
        pattern: &str,
        extended: bool,
        insensitive: bool,
        multiline: bool,
        replacement: Option<&str>,
    ) -> Result<()> {
        let mut state = self.state();
        let groups = if pattern.is_empty() {
            ensure!(
                !insensitive && !multiline,
                "cannot specify modifiers on empty regexp"
            );
            9
        } else {
            let flags = PatternFlags {
                insensitive,
                multiline,
            };
            state
                .patterns
                .compile(pattern, flags, extended)?
                .regex
                .groups
        };
        if let Some(text) = replacement {
            cached_replacement(&mut state.replacements, text)?.validate(groups)?;
        }
        Ok(())
    }

    pub(super) fn matches(
        &self,
        pattern: AddressPattern<'_>,
        line: &str,
        extended: bool,
    ) -> Result<bool> {
        let mut state = self.state();
        let State {
            patterns, input, ..
        } = &mut *state;
        let (compiled, _) = patterns.select(
            &mut self.previous.lock(),
            pattern.sed_source,
            PatternFlags {
                insensitive: pattern.case_insensitive,
                multiline: pattern.multiline,
            },
            Some(pattern.occurrence),
            extended,
        )?;
        fill_search_buffer(input, line);
        Ok(compiled.regex.search(input, 0)?.is_some())
    }

    pub(super) fn record_error(&self, error: anyhow::Error) {
        self.state().error.get_or_insert(error);
    }

    pub(super) fn substitute(
        &self,
        line: &str,
        pattern: &str,
        replacement: &str,
        flags: &SubstitutionFlags,
        extended: bool,
        origins: &mut Origins,
    ) -> Result<Option<String>> {
        let mut state = self.state();
        let State {
            patterns,
            replacements,
            input,
            ..
        } = &mut *state;
        let replacement = cached_replacement(replacements, replacement)?;
        let mut history = self.previous.lock();
        let (compiled, address) = patterns.select(
            &mut history,
            pattern,
            PatternFlags {
                insensitive: flags.case_insensitive,
                multiline: flags.multiline,
            },
            None,
            extended,
        )?;
        let regex = &compiled.regex;
        // GNU sed validates explicit replacements at compile time. An
        // address first used by a substitution is prepared for captures here.
        if !pattern.is_empty() {
            replacement.validate(regex.groups)?;
        } else if let Some(address) = address
            && !history.prepared_addresses.contains(&address)
        {
            replacement.validate(regex.groups)?;
            history.prepared_addresses.insert(address);
        }
        fill_search_buffer(input, line);
        let mut output = String::new();
        let mut edits = Vec::new();
        let mut start = 0;
        let mut copied = 0;
        let mut stored_offset = 0;
        let mut count = 0;
        let mut last_end = None;
        while start <= input.len() {
            let Some(groups) = regex.search(input, start)? else {
                break;
            };
            // GNU sed reuses its capture registers across substitutions.
            // A regular search reserves group zero and a trailing sentinel.
            // The one-character anchor shortcut only needs group zero.
            let registers = if compiled.anchor_only {
                1
            } else {
                regex.groups + 2
            };
            history.registers = history.registers.max(registers);
            let whole = groups[0]
                .as_ref()
                .expect("successful search has group zero");
            start = whole.end + usize::from(whole.is_empty());
            if whole.is_empty() && last_end == Some(whole.start) {
                continue;
            }
            last_end = Some(whole.end);
            count += 1;
            if count < flags.nth.unwrap_or(1) {
                continue;
            }
            output.extend(input[copied..whole.start].iter().copied().map(char::from));
            stored_offset += stored_len(&input[copied..whole.start]);
            let end = stored_offset + stored_len(&input[whole.clone()]);
            let before = output.len();
            replacement.expand(regex, &mut output, &groups, history.registers, input)?;
            if origins.needs_edit(stored_offset, end)
                && output[before..]
                    .chars()
                    .ne(input[whole.clone()].iter().copied().map(char::from))
            {
                edits.push((stored_offset..end, output.len() - before));
            }
            stored_offset = end;
            copied = whole.end;
            if !flags.global && flags.nth != Some(0) {
                break;
            }
        }
        if count < flags.nth.unwrap_or(1).max(1) {
            return Ok(None);
        }
        output.extend(input[copied..].iter().copied().map(char::from));
        origins.substitute(&edits);
        Ok(Some(output))
    }
}

pub(super) fn stored_len(input: &[u8]) -> usize {
    input.len() + input.iter().filter(|b| !b.is_ascii()).count()
}

#[derive(Default)]
struct Replacement {
    parts: Vec<ReplacementPart>,
    max_group: usize,
}

#[derive(Default)]
struct ReplacementPart {
    literal: Vec<u8>,
    group: Option<usize>,
    first_case: Option<bool>,
    rest_case: Option<bool>,
}

impl Replacement {
    fn parse(source: &[u8]) -> Self {
        let mut replacement = Self::default();
        let mut part = ReplacementPart::default();
        let mut bytes = source.iter().copied();
        while let Some(byte) = bytes.next() {
            let group = match byte {
                b'&' => 0,
                b'\\' => match bytes.next() {
                    Some(n @ b'0'..=b'9') => usize::from(n - b'0'),
                    Some(kind @ (b'u' | b'l' | b'U' | b'L' | b'E')) => {
                        let rest_case = part.rest_case;
                        replacement.parts.push(part);
                        part = ReplacementPart {
                            first_case: match kind {
                                b'u' => Some(true),
                                b'l' => Some(false),
                                _ => None,
                            },
                            rest_case: match kind {
                                b'U' => Some(true),
                                b'L' => Some(false),
                                b'E' => None,
                                _ => rest_case,
                            },
                            ..Default::default()
                        };
                        continue;
                    }
                    literal => {
                        // An escape starts a new literal run in GNU sed.
                        let rest_case = part.rest_case;
                        replacement.parts.push(part);
                        part = ReplacementPart {
                            literal: vec![literal.unwrap_or(b'\\')],
                            rest_case,
                            ..Default::default()
                        };
                        continue;
                    }
                },
                _ => {
                    part.literal.push(byte);
                    continue;
                }
            };
            part.group = Some(group);
            replacement.max_group = replacement.max_group.max(group);
            let rest_case = part.rest_case;
            replacement.parts.push(part);
            part = ReplacementPart {
                rest_case,
                ..Default::default()
            };
        }
        replacement.parts.push(part);
        replacement
    }

    fn validate(&self, groups: usize) -> Result<()> {
        ensure!(
            self.max_group <= groups,
            "invalid reference \\{} in replacement",
            self.max_group
        );
        Ok(())
    }

    fn expand(
        &self,
        regex: &Backend,
        out: &mut String,
        groups: &Captures,
        registers: usize,
        input: &[u8],
    ) -> Result<()> {
        let mut pending = None;
        for part in &self.parts {
            let mut first_case = part.first_case.or(pending.take());
            if !part.literal.is_empty() {
                append_replacement_bytes(
                    regex,
                    out,
                    &part.literal,
                    first_case.take(),
                    part.rest_case,
                )?;
            }
            if let Some(group) = part.group.filter(|&group| group < registers) {
                if let Some(range) = &groups[group]
                    && !range.is_empty()
                {
                    append_replacement_bytes(
                        regex,
                        out,
                        &input[range.clone()],
                        first_case,
                        part.rest_case,
                    )?;
                } else if part.first_case.is_some() {
                    pending = first_case;
                }
            }
        }
        Ok(())
    }
}

fn append_replacement_bytes(
    regex: &Backend,
    out: &mut String,
    input: &[u8],
    first: Option<bool>,
    rest: Option<bool>,
) -> Result<()> {
    if first.is_none() && rest.is_none() {
        out.extend(input.iter().copied().map(char::from));
        return Ok(());
    }
    regex.append_case(out, input, first, rest)
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
struct Backend {
    regex: regex::bytes::Regex,
    groups: usize,
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn push_sed_class_literal(output: &mut String, ch: char) {
    if matches!(ch, '[' | ']' | '^' | '\\' | '&' | '~' | '-') {
        output.push('\\');
    }
    output.push(ch);
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
enum SedClassMember<'a> {
    Literal(char),
    Named(&'a str),
    Equivalent(char),
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn take_sed_class_member<'a>(
    members: &mut &'a str,
    member: char,
    c_locale: bool,
) -> Result<SedClassMember<'a>> {
    use SedClassMember::*;

    *members = &members[member.len_utf8()..];
    if member != '[' {
        return Ok(Literal(member));
    }
    let Some(width) = crate::bre_converter::posix_element_tail_len(members) else {
        return Ok(Literal(member));
    };
    let (element, tail) = members.split_at(width);
    *members = tail;
    let marker = element.as_bytes()[0];
    if marker == b':' {
        let name = &element[1..element.len() - 2];
        ensure!(
            matches!(
                name,
                "alnum"
                    | "alpha"
                    | "blank"
                    | "cntrl"
                    | "digit"
                    | "graph"
                    | "lower"
                    | "print"
                    | "punct"
                    | "space"
                    | "upper"
                    | "xdigit"
            ),
            "Invalid character class name"
        );
        return Ok(Named(element));
    }

    // Rust regex has no locale collation tables. In the C locale only,
    // a one-byte collating symbol or equivalence class denotes that byte.
    ensure!(
        c_locale,
        "Locale-dependent sed bracket element is unsupported by the Rust regex backend"
    );
    let symbol = match element.as_bytes() {
        [_, byte, _, b']'] if byte.is_ascii() => char::from(*byte),
        _ => anyhow::bail!("Invalid collation character"),
    };
    Ok(if marker == b'.' {
        Literal(symbol)
    } else {
        Equivalent(symbol)
    })
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn push_sed_class(output: &mut String, mut members: &str, c_locale: bool) -> Result<()> {
    use SedClassMember::*;

    output.push('[');
    if let Some(tail) = members.strip_prefix('^') {
        output.push('^');
        members = tail;
    }

    let mut first = true;
    while let Some(member) = members.chars().next() {
        // A standalone hyphen is literal at either edge. A range consumes
        // both endpoints, so a following hyphen cannot start another range.
        ensure!(
            member != '-' || first || members == "-",
            "Invalid range end"
        );
        first = false;
        let start = take_sed_class_member(&mut members, member, c_locale)?;

        if let Some(tail) = members.strip_prefix('-')
            && let Some(end) = tail.chars().next()
        {
            members = tail;
            let end = take_sed_class_member(&mut members, end, c_locale)?;
            let (Literal(start), Literal(end)) = (start, end) else {
                anyhow::bail!("Invalid range end");
            };
            ensure!(start <= end, "Invalid range end");
            push_sed_class_literal(output, start);
            output.push('-');
            push_sed_class_literal(output, end);
        } else {
            match start {
                // Quote literal members before they can form Rust set operators.
                Literal(ch) | Equivalent(ch) => push_sed_class_literal(output, ch),
                Named(element) => {
                    output.push('[');
                    output.push_str(element);
                }
            }
        }
    }
    output.push(']');
    Ok(())
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
impl Backend {
    fn new(pattern: &[u8], extended: bool, insensitive: bool, multiline: bool) -> Result<Self> {
        let source = std::str::from_utf8(pattern)?;
        let locale = |category| {
            ["LC_ALL", category, "LANG"]
                .into_iter()
                .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()))
        };
        let ctype = locale("LC_CTYPE");
        let is_c = |locale: Option<&str>| matches!(locale, None | Some("C" | "POSIX"));
        let c_locale = is_c(ctype.as_deref()) && is_c(locale("LC_COLLATE").as_deref());
        let pattern = if extended {
            source.to_owned()
        } else {
            crate::bre_converter::convert_bre_to_pcre(source)
        };
        let mut converted = String::new();
        let mut rest = pattern.as_str();
        while let Some(ch) = rest.chars().next() {
            if ch == '[' {
                // Numeric escapes can introduce a bracket or POSIX marker
                // after the parser has scanned the original script.
                let width = crate::bre_converter::bracket_len(rest, true)
                    .ok_or_else(|| anyhow::anyhow!("Unmatched [, [^, [:, [., or [="))?;
                push_sed_class(&mut converted, &rest[1..width - 1], c_locale)?;
                rest = &rest[width..];
                continue;
            }
            converted.push(ch);
            rest = &rest[ch.len_utf8()..];
            if ch == '\\'
                && let Some(next) = rest.chars().next()
            {
                converted.push(next);
                rest = &rest[next.len_utf8()..];
            }
        }
        let regex = regex::bytes::RegexBuilder::new(&converted)
            .unicode(ctype.is_some_and(|s| s.to_ascii_lowercase().contains("utf")))
            .case_insensitive(insensitive)
            .multi_line(multiline)
            .dot_matches_new_line(!multiline)
            .build()?;
        Ok(Self {
            groups: regex.captures_len() - 1,
            regex,
        })
    }

    fn append_case(
        &self,
        out: &mut String,
        input: &[u8],
        mut first: Option<bool>,
        rest: Option<bool>,
    ) -> Result<()> {
        out.extend(input.iter().map(|&byte| {
            char::from(match first.take().or(rest) {
                Some(true) => byte.to_ascii_uppercase(),
                Some(false) => byte.to_ascii_lowercase(),
                None => byte,
            })
        }));
        Ok(())
    }

    fn search(&self, input: &[u8], start: usize) -> Result<Option<Captures>> {
        Ok(self
            .regex
            .captures_at(input, start)
            .map(|groups| std::array::from_fn(|i| groups.get(i).map(|m| m.range()))))
    }
}
