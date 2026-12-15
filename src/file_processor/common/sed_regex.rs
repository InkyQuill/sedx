//! BRE and ERE operate on original bytes, including embedded NUL.
use super::Origins;
use crate::command::{AddressPattern, SubstitutionFlags};
use anyhow::{Result, bail, ensure};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Mutex;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
use super::locale_regex::LocaleRegex as Backend;

pub(super) type Captures = [Option<Range<usize>>; 10];

// The cycle and origin model stores strings. One scalar per byte makes
// concatenation and LF splitting lossless even across partial UTF-8 edits.
// This representation must never be passed to a regex engine.
pub(crate) fn store(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

pub(crate) fn bytes(text: &str) -> Vec<u8> {
    text.chars().map(|ch| ch as u8).collect()
}

fn normalize(source: &str, replacement: bool) -> Result<Vec<u8>> {
    let mut input = source.bytes().peekable();
    let mut out = Vec::with_capacity(source.len());
    while let Some(ch) = input.next() {
        if ch != b'\\' {
            out.push(ch);
            continue;
        }
        let Some(kind) = input.next() else {
            out.push(ch);
            break;
        };
        let byte = match kind {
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
            b'x' | b'd' | b'o' => {
                let base = match kind {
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
                let byte = value.map_or(kind, |n| n as u8);
                if replacement && matches!(byte, b'&' | b'\\') {
                    out.push(b'\\');
                }
                byte
            }
            _ => {
                out.push(b'\\');
                kind
            }
        };
        out.push(byte);
    }
    Ok(out)
}

#[derive(Default)]
pub(super) struct Engine(Mutex<State>);

#[derive(Default)]
struct State {
    patterns: HashMap<Key, Backend>,
    replacements: HashMap<String, std::sync::Arc<[u8]>>,
    last: Option<Key>,
    error: Option<anyhow::Error>,
}

#[derive(Clone, Hash, Eq, PartialEq)]
struct Key {
    source: String,
    insensitive: bool,
    multiline: bool,
}

impl Key {
    fn new(pattern: &str, insensitive: bool, multiline: bool) -> Self {
        Self {
            source: pattern.to_owned(),
            insensitive,
            multiline,
        }
    }
}

impl State {
    fn compile(&mut self, key: &Key, extended: bool) -> Result<&Backend> {
        if !self.patterns.contains_key(key) {
            let pattern = normalize(&key.source, false)?;
            let regex = Backend::new(&pattern, extended, key.insensitive, key.multiline)?;
            self.patterns.insert(key.clone(), regex);
        }
        Ok(&self.patterns[key])
    }

    fn replacement(&mut self, text: &str) -> Result<std::sync::Arc<[u8]>> {
        if let Some(compiled) = self.replacements.get(text) {
            return Ok(compiled.clone());
        }
        let compiled = std::sync::Arc::<[u8]>::from(normalize(text, true)?);
        self.replacements.insert(text.to_owned(), compiled.clone());
        Ok(compiled)
    }

    fn select(&mut self, key: Key, extended: bool) -> Result<&Backend> {
        let key = if key.source.is_empty() {
            self.last
                .clone()
                .ok_or_else(|| anyhow::anyhow!("no previous regular expression"))?
        } else {
            self.last = Some(key.clone());
            key
        };
        self.compile(&key, extended)
    }
}

impl Engine {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn reset(&self) {
        let mut state = self.state();
        state.last = None;
        state.error = None;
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
        let key = Key::new(pattern, insensitive, multiline);
        let mut state = self.state();
        let groups = if key.source.is_empty() {
            ensure!(
                !key.insensitive && !key.multiline,
                "cannot specify modifiers on empty regexp"
            );
            9
        } else {
            state.compile(&key, extended)?.groups
        };
        if let Some(text) = replacement {
            let normalized = state.replacement(text)?;
            let mut chars = normalized.iter().copied();
            while let Some(ch) = chars.next() {
                if ch == b'\\'
                    && let Some(n @ b'1'..=b'9') = chars.next()
                {
                    ensure!(
                        usize::from(n - b'0') <= groups,
                        "invalid reference \\{} in replacement",
                        char::from(n)
                    );
                }
            }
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
        let regex = state.select(
            Key::new(
                pattern.sed_source,
                pattern.case_insensitive,
                pattern.multiline,
            ),
            extended,
        )?;
        Ok(regex.search(&bytes(line), 0)?.is_some())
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
    ) -> Result<(String, bool)> {
        let mut state = self.state();
        let replacement = state.replacement(replacement)?;
        let regex = state.select(
            Key::new(pattern, flags.case_insensitive, flags.multiline),
            extended,
        )?;
        let input = bytes(line);
        let mut output = String::new();
        let mut edits = Vec::new();
        let mut start = 0;
        let mut copied = 0;
        let mut stored_offset = 0;
        let mut count = 0;
        let mut last_end = None;
        while start <= input.len() {
            let Some(groups) = regex.search(&input, start)? else {
                break;
            };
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
            expand(&mut output, &replacement, &groups, &input)?;
            if output[before..]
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
            return Ok((line.to_owned(), false));
        }
        output.extend(input[copied..].iter().copied().map(char::from));
        origins.substitute(&edits);
        Ok((output, true))
    }
}

fn stored_len(input: &[u8]) -> usize {
    input.len() + input.iter().filter(|b| !b.is_ascii()).count()
}

fn expand(out: &mut String, replacement: &[u8], groups: &Captures, input: &[u8]) -> Result<()> {
    let mut chars = replacement.iter();
    let mut next_case = None;
    let mut persistent_case = None;
    while let Some(ch) = chars.next() {
        let data = match ch {
            b'&' => &input[groups[0].clone().unwrap()],
            b'\\' => match chars.next() {
                Some(n @ b'0'..=b'9') => {
                    let Some(range) = &groups[usize::from(n - b'0')] else {
                        continue;
                    };
                    &input[range.clone()]
                }
                Some(kind @ (b'u' | b'l')) => {
                    next_case = Some(*kind == b'u');
                    continue;
                }
                Some(kind @ (b'U' | b'L' | b'E')) => {
                    persistent_case = (*kind != b'E').then_some(*kind == b'U');
                    next_case = None;
                    continue;
                }
                Some(literal) => std::slice::from_ref(literal),
                None => bail!("trailing backslash in replacement"),
            },
            _ => std::slice::from_ref(ch),
        };
        for &byte in data {
            let value = match next_case.take().or(persistent_case) {
                Some(true) => byte.to_ascii_uppercase(),
                Some(false) => byte.to_ascii_lowercase(),
                None => byte,
            };
            out.push(char::from(value));
        }
    }
    Ok(())
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
struct Backend {
    regex: regex::bytes::Regex,
    groups: usize,
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
impl Backend {
    fn new(pattern: &[u8], extended: bool, insensitive: bool, multiline: bool) -> Result<Self> {
        let source = std::str::from_utf8(pattern)?;
        let pattern = if extended {
            source.to_owned()
        } else {
            crate::bre_converter::convert_bre_to_pcre(source)
        };
        // A backslash inside a GNU bracket expression is a member of
        // the class. Quote it for Rust, which otherwise escapes the next byte.
        let mut converted = String::new();
        let mut rest = pattern.as_str();
        while let Some(ch) = rest.chars().next() {
            if ch == '['
                && let Some(width) = crate::bre_converter::bracket_len(rest)
            {
                converted.push_str(&rest[..width].replace('\\', r"\\"));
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
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()));
        let regex = regex::bytes::RegexBuilder::new(&converted)
            .unicode(locale.is_some_and(|s| s.to_ascii_lowercase().contains("utf")))
            .case_insensitive(insensitive)
            .multi_line(multiline)
            .dot_matches_new_line(!multiline)
            .build()?;
        Ok(Self {
            groups: regex.captures_len() - 1,
            regex,
        })
    }

    fn search(&self, input: &[u8], start: usize) -> Result<Option<Captures>> {
        Ok(self
            .regex
            .captures_at(input, start)
            .map(|groups| std::array::from_fn(|i| groups.get(i).map(|m| m.range()))))
    }
}
