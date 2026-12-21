//! Regex Error Handling
//!
//! This module provides enhanced error messages for regex compilation failures,
//! helping users understand and fix their regex patterns.

use crate::cli::RegexFlavor;
use crate::terminal_text::{visible, visible_lines};
use regex::Error as RegexError;

/// Enhanced regex error with helpful context
#[derive(Debug, Clone, PartialEq)]
pub struct EnhancedRegexError {
    /// The original pattern that failed to compile
    pub pattern: String,
    /// The regex flavor being used
    pub flavor: RegexFlavor,
    /// The type of error that occurred
    pub error_type: RegexErrorType,
    /// Suggested fix for the error
    pub suggestion: Option<String>,
}

impl std::fmt::Display for EnhancedRegexError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.display())
    }
}

impl std::error::Error for EnhancedRegexError {}

/// Types of regex errors with specific diagnostic information
#[derive(Debug, Clone, PartialEq)]
pub enum RegexErrorType {
    /// Syntax error in the regex pattern
    Syntax {
        message: String,
        position: Option<usize>,
    },
    /// Invalid escape sequence
    InvalidEscape { sequence: String, position: usize },
    /// Unclosed group/bracket/brace
    UnclosedDelimiter {
        delimiter: char, // '(', '[', '{'
        position: usize,
    },
    /// Invalid quantifier (e.g., `**`, `*?+`, nothing to repeat)
    InvalidQuantifier {
        message: String,
        position: Option<usize>,
    },
    /// Lookbehind/lookahead not supported or invalid
    LookaroundError {
        message: String,
        position: Option<usize>,
    },
    /// Invalid backreference
    InvalidBackreference {
        message: String,
        position: Option<usize>,
    },
    /// Other regex error
    #[allow(dead_code)]
    // Exhaustive fallback variant in the public RegexErrorType enum; matched in format/suggestion arms.
    Other { message: String },
}

impl EnhancedRegexError {
    /// Create a regex error from a regex::Error with context
    pub fn from_regex_error(err: &RegexError, pattern: &str, flavor: RegexFlavor) -> Self {
        let error_msg = err.to_string();
        let error_type = Self::classify_error(&error_msg, pattern, flavor);

        let suggestion = Self::generate_suggestion(&error_type, pattern, flavor);

        EnhancedRegexError {
            pattern: pattern.to_string(),
            flavor,
            error_type,
            suggestion,
        }
    }

    /// Classify the regex error into a specific type
    fn classify_error(error_msg: &str, pattern: &str, flavor: RegexFlavor) -> RegexErrorType {
        // The compiler includes the pattern in its message. Classify counted
        // repetitions using the error text, before looking for other delimiters.
        if error_msg.lines().next_back().is_some_and(|line| {
            line.starts_with("error: repetition ")
                || line.starts_with("error: invalid repetition count ")
                || line == "error: unclosed counted repetition"
                || line == "error: decimal literal invalid"
        }) {
            return RegexErrorType::InvalidQuantifier {
                message: error_msg.to_string(),
                position: find_invalid_quantifier(pattern),
            };
        }

        let lower_msg = error_msg.to_lowercase();

        // Check for unclosed delimiters
        if lower_msg.contains("unclosed") || lower_msg.contains("unterminated") {
            if (lower_msg.contains("parenthesis") || lower_msg.contains("group"))
                && let Some(pos) = find_unclosed_delimiter(pattern, '(', ')')
            {
                return RegexErrorType::UnclosedDelimiter {
                    delimiter: '(',
                    position: pos,
                };
            }
            if (lower_msg.contains("bracket") || lower_msg.contains("character class"))
                && let Some(pos) = find_unclosed_delimiter(pattern, '[', ']')
            {
                return RegexErrorType::UnclosedDelimiter {
                    delimiter: '[',
                    position: pos,
                };
            }
            if (lower_msg.contains("brace") || lower_msg.contains("quantifier"))
                && let Some(pos) = find_unclosed_delimiter(pattern, '{', '}')
            {
                return RegexErrorType::UnclosedDelimiter {
                    delimiter: '{',
                    position: pos,
                };
            }
        }

        // Check for invalid escape sequences
        if (lower_msg.contains("escape") || lower_msg.contains("backslash"))
            && let Some(pos) = find_invalid_escape(pattern, flavor)
        {
            return RegexErrorType::InvalidEscape {
                sequence: extract_escape_at(pattern, pos),
                position: pos,
            };
        }

        // Check for invalid quantifiers
        if lower_msg.contains("quantifier")
            || lower_msg.contains("repeat")
            || lower_msg.contains("repetition operator")
        {
            // Find the problematic quantifier
            if let Some(pos) = find_invalid_quantifier(pattern) {
                return RegexErrorType::InvalidQuantifier {
                    message: error_msg.to_string(),
                    position: Some(pos),
                };
            }
            return RegexErrorType::InvalidQuantifier {
                message: error_msg.to_string(),
                position: None,
            };
        }

        // Check for lookaround errors
        if lower_msg.contains("lookaround")
            || lower_msg.contains("lookahead")
            || lower_msg.contains("lookbehind")
        {
            return RegexErrorType::LookaroundError {
                message: error_msg.to_string(),
                position: None,
            };
        }

        // Check for backreference errors
        if lower_msg.contains("backreference") || lower_msg.contains("reference") {
            return RegexErrorType::InvalidBackreference {
                message: error_msg.to_string(),
                position: None,
            };
        }

        // Default to syntax error
        RegexErrorType::Syntax {
            message: error_msg.to_string(),
            position: None,
        }
    }

    /// Generate a helpful suggestion based on the error type and regex flavor
    fn generate_suggestion(
        error_type: &RegexErrorType,
        pattern: &str,
        flavor: RegexFlavor,
    ) -> Option<String> {
        match error_type {
            RegexErrorType::UnclosedDelimiter {
                delimiter,
                position,
            } => {
                let closer = match delimiter {
                    '(' => ')',
                    '[' => ']',
                    '{' => '}',
                    _ => return None,
                };
                Some(format!(
                    "Add a closing '{}' to match the opening '{}' at position {}. \
                    Pattern: \"{}{}\"",
                    closer, delimiter, position, visible(pattern), closer
                ))
            }

            RegexErrorType::InvalidEscape {
                sequence,
                position: _,
            } => {
                match (sequence.as_str(), flavor) {
                    // BRE-specific issues
                    ("\\(", RegexFlavor::PCRE) => Some("In PCRE mode (default), parentheses are meta-characters. \
                            Use '(' directly, or use -B (BRE mode) if you meant '\\('. \
                            For a literal '(', use '\\('.".to_string()),
                    ("\\)", RegexFlavor::PCRE) => Some("In PCRE mode (default), ')' is a meta-character. \
                            Use ')' directly, or use -B (BRE mode) if you meant '\\)'. \
                            For a literal ')', use '\\)'.".to_string()),
                    ("\\{", RegexFlavor::PCRE) => Some("In PCRE mode (default), '{' starts a quantifier. \
                            Use '{' directly for quantifiers like 'a{3}', or use -B (BRE mode) if you meant '\\{'.".to_string()),
                    ("\\+", RegexFlavor::PCRE) => Some("In PCRE mode (default), '+' is a meta-character (one or more). \
                            Use '+' directly, or use -B (BRE mode) if you meant '\\+' as a quantifier. \
                            For a literal '+', use '\\+'.".to_string()),
                    ("\\?", RegexFlavor::PCRE) => Some("In PCRE mode (default), '?' is a meta-character (zero or one). \
                            Use '?' directly, or use -B (BRE mode) if you meant '\\?'. \
                            For a literal '?', use '\\?'.".to_string()),
                    ("\\|", RegexFlavor::PCRE) => Some("In PCRE mode (default), '|' is the alternation operator. \
                            Use '|' directly, or use -B (BRE mode) if you meant '\\|'. \
                            For a literal '|', use '\\|'.".to_string()),
                    // BRE-specific issues
                    ("(", RegexFlavor::BRE) => Some("In BRE mode (-B), parentheses must be escaped: '\\(' not '('. \
                            Use -E (ERE mode) or remove -B for PCRE mode to use '(' directly.".to_string()),
                    (")", RegexFlavor::BRE) => Some("In BRE mode (-B), parentheses must be escaped: '\\)' not ')'. \
                            Use -E (ERE mode) or remove -B for PCRE mode to use ')' directly.".to_string()),
                    ("{", RegexFlavor::BRE) => Some("In BRE mode (-B), braces must be escaped: '\\{' not '{'. \
                            Use -E (ERE mode) or remove -B for PCRE mode.".to_string()),
                    ("+", RegexFlavor::BRE) => Some("In BRE mode (-B), '+' is a literal character. \
                            Use '\\+' for the quantifier (one or more), or use -E for ERE mode.".to_string()),
                    ("?", RegexFlavor::BRE) => Some("In BRE mode (-B), '?' is a literal character. \
                            Use '\\?' for the quantifier (zero or one), or use -E for ERE mode.".to_string()),
                    ("|", RegexFlavor::BRE) => Some("In BRE mode (-B), '|' is a literal character. \
                            Use '\\|' for alternation, or use -E for ERE mode.".to_string()),
                    // Generic escape issues
                    (seq, _) => {
                        let seq = visible(seq);
                        Some(format!(
                            "The escape sequence '{seq}' is not recognized. \
                            In PCRE mode, common escapes are: \\n, \\t, \\r, \\xHH, \\uHHHH, \\x{{HHHHHH}}. \
                            For a literal '{seq}', use '\\{seq}'."
                        ))
                    }
                }
            }

            RegexErrorType::InvalidQuantifier {
                message,
                position: _,
            } => {
                if message.to_lowercase().contains("nothing to repeat") {
                    Some("A quantifier (*, +, ?, {n}) has nothing to repeat. \
                        Place it after a character or group, e.g., 'a*', '(foo)+', 'bar{3}'.".to_string())
                } else if message.to_lowercase().contains("invalid range") {
                    Some("Quantifier ranges must be valid: '{n}', '{n,}', or '{n,m}' where n <= m. \
                        Example: 'a{2,5}' matches 2 to 5 'a's.".to_string())
                } else {
                    Some("Check your quantifier syntax: * (zero or more), + (one or more), ? (zero or one), {n,m} (n to m times).".to_string())
                }
            }

            RegexErrorType::LookaroundError { .. } => Some("Rust's regex crate (used by SedX) has limited lookaround support. \
                    Fixed-width lookbehinds are supported: (?<=pattern), (?<!pattern). \
                    Lookaheads are supported: (?=pattern), (?!pattern). \
                    Variable-width lookbehinds are NOT supported.".to_string()),

            RegexErrorType::InvalidBackreference { .. } => match flavor {
                RegexFlavor::BRE => Some("In BRE mode, backreferences use \\1, \\2, etc. in patterns. \
                            Make sure you have capturing groups \\(...\\) before referencing them. \
                            Note: SedX converts BRE to PCRE internally, so \\1 becomes $1.".to_string()),
                RegexFlavor::ERE => Some("In ERE mode, backreferences use \\1, \\2, etc. in replacement strings. \
                            In patterns, use $1, $2, etc. for backreferences. \
                            Make sure you have capturing groups before referencing them.".to_string()),
                RegexFlavor::PCRE => Some("In PCRE mode, backreferences use $1, $2, etc. in both patterns and replacements. \
                            Make sure you have capturing groups (...) before referencing them.".to_string()),
            },

            RegexErrorType::Syntax { .. } => {
                // Try to provide a more helpful message based on the pattern
                if pattern.contains('[') && !pattern.contains(']') {
                    Some("Unclosed character class '[...]'. Add a closing ']'.".to_string())
                } else if pattern.contains('(') && !pattern.contains(')') {
                    Some("Unclosed group '(...)'. Add a closing ')'.".to_string())
                } else if pattern.contains('*') && pattern.ends_with('*') {
                    Some("Quantifier '*' at the end of pattern has nothing to repeat.".to_string())
                } else {
                    Some("Check your regex syntax. Common issues: \
                        - Escape special characters: . + * ? ^ $ | ( ) [ ] { } \\ \
                        - Use proper quantifiers: a* a+ a? a{3} \
                        - Close all groups and character classes".to_string())
                }
            }

            RegexErrorType::Other { message } => Some(format!(
                "Error: {}. For help, visit: https://docs.rs/regex/latest/regex/",
                visible(message)
            )),
        }
    }

    /// Format the error as a user-friendly message
    pub fn display(&self) -> String {
        let flavor_name = match self.flavor {
            RegexFlavor::PCRE => "PCRE (default)",
            RegexFlavor::ERE => "ERE (extended regex, -E flag)",
            RegexFlavor::BRE => "BRE (basic regex, -B flag)",
        };

        let mut output = format!("Regex Error in {} mode\n", flavor_name);
        output.push_str(&format!("  Pattern: \"{}\"\n", visible(&self.pattern)));

        match &self.error_type {
            RegexErrorType::Syntax {
                message,
                position: _,
            } => {
                output.push_str("  Type: Syntax error\n");
                output.push_str(&format!("  Details: {}\n", visible_lines(message)));
            }
            RegexErrorType::InvalidEscape { sequence, position } => {
                output.push_str("  Type: Invalid escape sequence\n");
                output.push_str(&format!(
                    "  Sequence: '{}' at position {}\n",
                    visible(sequence),
                    position
                ));
            }
            RegexErrorType::UnclosedDelimiter {
                delimiter,
                position,
            } => {
                output.push_str("  Type: Unclosed delimiter\n");
                output.push_str(&format!(
                    "  Missing closing '{}' for opening '{}' at position {}\n",
                    match delimiter {
                        '(' => ')',
                        '[' => ']',
                        '{' => '}',
                        _ => '?',
                    },
                    delimiter,
                    position
                ));
            }
            RegexErrorType::InvalidQuantifier {
                message,
                position: _,
            } => {
                output.push_str("  Type: Invalid quantifier\n");
                output.push_str(&format!("  Details: {}\n", visible_lines(message)));
            }
            RegexErrorType::LookaroundError { message, .. } => {
                output.push_str("  Type: Lookaround error\n");
                output.push_str(&format!("  Details: {}\n", visible_lines(message)));
            }
            RegexErrorType::InvalidBackreference { message, .. } => {
                output.push_str("  Type: Backreference error\n");
                output.push_str(&format!("  Details: {}\n", visible_lines(message)));
            }
            RegexErrorType::Other { message } => {
                output.push_str("  Type: Other error\n");
                output.push_str(&format!("  Details: {}\n", visible_lines(message)));
            }
        }

        if let Some(ref suggestion) = self.suggestion {
            output.push_str(&format!("  Suggestion: {}\n", visible_lines(suggestion)));
        }

        output
    }
}

/// Helper: Find the position of an unclosed delimiter
fn find_unclosed_delimiter(pattern: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0;
    let mut in_char_class = false;
    let mut chars = pattern.chars().enumerate();

    for (_i, c) in &mut chars {
        if c == '[' && open != '[' {
            in_char_class = true;
        } else if c == ']' && open != '[' {
            in_char_class = false;
        }

        if !in_char_class || open == '[' {
            if c == open {
                depth += 1;
            } else if c == close {
                depth -= 1;
            }
        }
    }

    // If depth > 0, we have unclosed opening delimiters
    if depth > 0 {
        // Find the position of the last unmatched opening delimiter
        let mut depth = 0;
        let mut in_char_class = false;
        let mut last_open_pos = 0;

        for (i, c) in pattern.chars().enumerate() {
            if c == '[' && open != '[' {
                in_char_class = true;
            } else if c == ']' && open != '[' {
                in_char_class = false;
            }

            if !in_char_class || open == '[' {
                if c == open {
                    depth += 1;
                    last_open_pos = i;
                } else if c == close {
                    depth -= 1;
                }
            }
        }

        if depth > 0 { Some(last_open_pos) } else { None }
    } else {
        None
    }
}

/// Helper: Find invalid escape sequences in a pattern
fn find_invalid_escape(pattern: &str, flavor: RegexFlavor) -> Option<usize> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            let _escape_str = format!("\\{}", next);

            // Check if this is a valid escape sequence
            let is_valid = match next {
                // Special characters that are always valid escapes
                'n' | 't' | 'r' | 'f' | '0' => true,
                // Meta-characters that are valid to escape
                '\\' | '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}'
                | '|' => true,
                // Hex and Unicode escapes
                'x' | 'u' | 'U' => true,
                // Word/non-word/digit/non-digit/space/non-space
                'w' | 'W' | 'd' | 'D' | 's' | 'S' | 'b' | 'B' => true,
                // In BRE mode, these ARE valid escapes
                _ if matches!(flavor, RegexFlavor::BRE)
                    && matches!(next, '(' | ')' | '{' | '}' | '+' | '?' | '|') =>
                {
                    true
                }
                // In BRE/ERE, backreferences
                '1'..='9' => true,
                '&' if matches!(flavor, RegexFlavor::BRE | RegexFlavor::ERE) => true,
                // Otherwise, might be invalid
                _ => false,
            };

            if !is_valid {
                return Some(i);
            }
            i += 2;
        } else {
            i += 1;
        }
    }

    None
}

/// Helper: Extract the escape sequence at a given position
fn extract_escape_at(pattern: &str, pos: usize) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    if pos < chars.len() && chars[pos] == '\\' {
        if pos + 1 < chars.len() {
            format!("\\{}", chars[pos + 1])
        } else {
            "\\".to_string()
        }
    } else {
        format!("{}", chars.get(pos).unwrap_or(&' '))
    }
}

/// Locate an invalid quantifier after the regex engine has rejected the pattern.
fn find_invalid_quantifier(pattern: &str) -> Option<usize> {
    let mut chars = pattern.chars().enumerate().peekable();
    let mut needs_operand = true;
    let mut verbose = false;
    let mut group_modes = Vec::new();

    // Counted repeats consume their digits and whitespace once. A malformed
    // repeat ends the scan at its opener.
    loop {
        skip_regex_whitespace(&mut chars, verbose, false);
        let (position, ch) = chars.next()?;
        match ch {
            '\\' => {
                match chars.next()?.1 {
                    'b' => {
                        // Only an adjacent brace can start a special word boundary.
                        // Its first significant character distinguishes it from a repeat.
                        if let Some((brace, _)) = chars.next_if(|&(_, ch)| ch == '{') {
                            skip_regex_whitespace(&mut chars, verbose, false);
                            if matches!(chars.peek(), Some((_, 'a'..='z' | 'A'..='Z' | '-'))) {
                                skip_braced_escape(&mut chars, verbose)?;
                            } else if !consume_counted_repeat(&mut chars, verbose) {
                                return Some(brace);
                            }
                        }
                    }
                    escape => skip_regex_escape(&mut chars, escape, verbose)?,
                }
            }
            '[' => skip_regex_class(&mut chars, verbose)?,
            '(' => {
                let outer_mode = verbose;
                skip_regex_whitespace(&mut chars, verbose, false);
                if let Some((question, _)) = chars.next_if(|&(_, ch)| ch == '?') {
                    if matches!(chars.peek(), Some((_, ')'))) {
                        return Some(question);
                    }
                    if matches!(chars.peek(), Some((_, 'P' | '<'))) {
                        chars.by_ref().find(|&(_, ch)| ch == '>');
                    } else {
                        let mut enable_flag = true;
                        let scoped = loop {
                            skip_regex_whitespace(&mut chars, outer_mode, false);
                            match chars.next()?.1 {
                                '-' => enable_flag = false,
                                'x' => verbose = enable_flag,
                                ')' => break false,
                                ':' => break true,
                                _ => {}
                            }
                        };
                        if !scoped {
                            needs_operand = true;
                            continue;
                        }
                    }
                }
                group_modes.push(outer_mode);
                needs_operand = true;
                continue;
            }
            ')' => verbose = group_modes.pop().unwrap_or(false),
            '|' => {
                needs_operand = true;
                continue;
            }
            '*' | '+' | '?' | '{' if needs_operand => return Some(position),
            '{' if !consume_counted_repeat(&mut chars, verbose) => return Some(position),
            _ => {}
        }
        needs_operand = false;
    }
}

fn skip_regex_class(
    chars: &mut std::iter::Peekable<impl Iterator<Item = (usize, char)> + Clone>,
    verbose: bool,
) -> Option<()> {
    let mut depth = 1;
    skip_class_opening(chars, verbose);
    while depth > 0 {
        skip_regex_whitespace(chars, verbose, false);
        match chars.next()?.1 {
            '[' => {
                depth += 1;
                skip_class_opening(chars, verbose);
            }
            ']' => depth -= 1,
            op @ ('&' | '-' | '~') if chars.next_if(|&(_, ch)| ch == op).is_some() => {}
            member => {
                skip_class_member(chars, member, verbose)?;
                skip_regex_whitespace(chars, verbose, false);
                if matches!(chars.peek(), Some((_, '-'))) {
                    let mut endpoint = chars.clone();
                    endpoint.next();
                    // A single range separator makes '[' a literal endpoint.
                    // The parser's lookahead skips whitespace and a leading '#',
                    // but can still see the first non-space character in the
                    // comment. Consuming the endpoint skips the entire comment.
                    if verbose {
                        skip_regex_whitespace(&mut endpoint, false, true);
                        if endpoint.next_if(|&(_, ch)| ch == '#').is_some() {
                            skip_regex_whitespace(&mut endpoint, false, true);
                        }
                    }
                    if !matches!(endpoint.peek(), Some((_, ']' | '-'))) {
                        chars.next();
                        skip_regex_whitespace(chars, verbose, false);
                        let (_, member) = chars.next()?;
                        skip_class_member(chars, member, verbose)?;
                    }
                }
            }
        }
    }
    Some(())
}

fn skip_class_opening(
    chars: &mut std::iter::Peekable<impl Iterator<Item = (usize, char)>>,
    verbose: bool,
) {
    skip_regex_whitespace(chars, verbose, false);
    chars.next_if(|&(_, ch)| ch == '^');
    skip_regex_whitespace(chars, verbose, false);
    if chars.next_if(|&(_, ch)| ch == '-').is_some() {
        skip_regex_whitespace(chars, verbose, false);
        while chars.next_if(|&(_, ch)| ch == '-').is_some() {
            skip_regex_whitespace(chars, verbose, false);
        }
    } else {
        chars.next_if(|&(_, ch)| ch == ']');
    }
}

fn skip_class_member(
    chars: &mut std::iter::Peekable<impl Iterator<Item = (usize, char)>>,
    member: char,
    verbose: bool,
) -> Option<()> {
    if member == '\\' {
        let escape = chars.next()?.1;
        skip_regex_escape(chars, escape, verbose)?;
    }
    Some(())
}

fn skip_regex_escape(
    chars: &mut std::iter::Peekable<impl Iterator<Item = (usize, char)>>,
    escape: char,
    verbose: bool,
) -> Option<()> {
    let hex_digits = match escape {
        'p' | 'P' => 0,
        'x' => 2,
        'u' => 4,
        'U' => 8,
        _ => return Some(()),
    };
    skip_regex_whitespace(chars, verbose, false);
    if chars.next_if(|&(_, ch)| ch == '{').is_some() {
        return skip_braced_escape(chars, verbose);
    }
    for _ in 0..hex_digits {
        chars.next_if(|&(_, ch)| ch.is_ascii_hexdigit())?;
        skip_regex_whitespace(chars, verbose, false);
    }
    if hex_digits == 0 {
        chars.next()?;
    }
    Some(())
}

fn skip_braced_escape(
    chars: &mut std::iter::Peekable<impl Iterator<Item = (usize, char)>>,
    verbose: bool,
) -> Option<()> {
    loop {
        skip_regex_whitespace(chars, verbose, false);
        if chars.next()?.1 == '}' {
            return Some(());
        }
    }
}

fn consume_counted_repeat(
    chars: &mut std::iter::Peekable<impl Iterator<Item = (usize, char)>>,
    verbose: bool,
) -> bool {
    let Some(min) = consume_repeat_count(chars, verbose) else {
        return false;
    };
    if chars.next_if(|&(_, ch)| ch == ',').is_some() {
        skip_regex_whitespace(chars, verbose, false);
        if !matches!(chars.peek(), Some((_, '}')))
            && consume_repeat_count(chars, verbose).is_none_or(|max| max < min)
        {
            return false;
        }
    }
    chars.next_if(|&(_, ch)| ch == '}').is_some()
}

fn consume_repeat_count(
    chars: &mut std::iter::Peekable<impl Iterator<Item = (usize, char)>>,
    verbose: bool,
) -> Option<u32> {
    skip_regex_whitespace(chars, verbose, true);
    let (_, first) = chars.next_if(|&(_, ch)| ch.is_ascii_digit())?;
    let mut count = first.to_digit(10)?;
    skip_regex_whitespace(chars, verbose, false);
    while let Some((_, digit)) = chars.next_if(|&(_, ch)| ch.is_ascii_digit()) {
        count = count.checked_mul(10)?.checked_add(digit.to_digit(10)?)?;
        skip_regex_whitespace(chars, verbose, false);
    }
    skip_regex_whitespace(chars, verbose, true);
    Some(count)
}

fn skip_regex_whitespace(
    chars: &mut std::iter::Peekable<impl Iterator<Item = (usize, char)>>,
    verbose: bool,
    in_repeat: bool,
) {
    if verbose || in_repeat {
        while let Some((_, ch)) =
            chars.next_if(|&(_, ch)| ch.is_whitespace() || (verbose && ch == '#'))
        {
            if ch == '#' {
                chars.by_ref().find(|&(_, ch)| ch == '\n');
            }
        }
    }
}

/// Convert a regex error to a helpful anyhow::Error
pub fn enhanced_regex_error_to_anyhow(
    err: &regex::Error,
    pattern: &str,
    flavor: RegexFlavor,
) -> anyhow::Error {
    EnhancedRegexError::from_regex_error(err, pattern, flavor).into()
}

/// Compile a regex with enhanced error reporting
pub fn compile_regex_with_context(
    pattern: &str,
    flavor: RegexFlavor,
    case_insensitive: bool,
) -> Result<regex::Regex, anyhow::Error> {
    use regex::{Regex, RegexBuilder};

    let result = if case_insensitive {
        RegexBuilder::new(pattern).case_insensitive(true).build()
    } else {
        Regex::new(pattern)
    };

    match result {
        Ok(re) => Ok(re),
        Err(err) => Err(enhanced_regex_error_to_anyhow(&err, pattern, flavor)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unclosed_parenthesis() {
        let pattern = r#"(foo"#;
        let err = regex::Regex::new(pattern).unwrap_err();
        let enhanced = EnhancedRegexError::from_regex_error(&err, pattern, RegexFlavor::PCRE);

        assert!(matches!(
            enhanced.error_type,
            RegexErrorType::UnclosedDelimiter { .. }
        ));
        assert!(enhanced.suggestion.is_some());
    }

    #[test]
    fn test_unclosed_bracket() {
        let pattern = r#"[abc"#;
        let err = regex::Regex::new(pattern).unwrap_err();
        let enhanced = EnhancedRegexError::from_regex_error(&err, pattern, RegexFlavor::PCRE);

        assert!(matches!(
            enhanced.error_type,
            RegexErrorType::UnclosedDelimiter { .. }
        ));
    }

    #[test]
    fn test_invalid_quantifier_nothing_to_repeat() {
        let pattern = r#"*"#;
        let err = regex::Regex::new(pattern).unwrap_err();
        let enhanced = EnhancedRegexError::from_regex_error(&err, pattern, RegexFlavor::PCRE);

        assert!(matches!(
            enhanced.error_type,
            RegexErrorType::InvalidQuantifier { .. }
        ));
        assert!(enhanced.suggestion.is_some());
    }

    #[test]
    fn brace_quantifier_diagnostics_keep_character_positions() {
        assert_eq!(find_invalid_quantifier("猫{"), Some(1));
        assert_eq!(find_invalid_quantifier("猫{}"), Some(1));
        assert_eq!(find_invalid_quantifier("猫{2}"), None);
    }

    #[test]
    fn counted_repeat_scan_checks_only_the_current_repeat() {
        for pattern in [
            "a{0}",
            "a{1}",
            "a{2}",
            "a{12}",
            "a{2,}",
            "a{12,}",
            "a{2,5}",
            "a{12,34}",
            "a{ 2 , 5 }",
            "a{4294967295}",
        ] {
            assert_eq!(find_invalid_quantifier(pattern), None, "{pattern}");
        }
        for (pattern, position) in [
            ("a{", 1),
            ("a{}", 1),
            ("a{2", 1),
            ("a{2,", 1),
            ("a{x}", 1),
            ("a{2x}", 1),
            ("a{2,,3}", 1),
            ("a{5,2}", 1),
            ("a{a{2}", 1),
            ("a{}b{2,3}", 1),
            ("a{2}b{}", 5),
            ("😀猫{}", 2),
            ("猫{2}😀{}", 5),
            (r"\{猫{}", 3),
            ("[{}]猫{}", 5),
            ("[^]{}]猫{}", 7),
            (r"\b{5,2}", 2),
            (r"\b{start}猫{}", 10),
            (r"\p{Greek}猫{}", 10),
            ("a{4294967296}", 1),
            ("{2}", 0),
            ("*", 0),
            ("(+", 1),
            ("a|?", 2),
            ("(?:{2})", 3),
            ("(?)", 1),
            ("(?i){2}", 4),
            ("(?x)a{2 #comment\n}猫{}", 19),
            ("(?x:a{1 2})猫{}", 12),
        ] {
            assert_eq!(
                find_invalid_quantifier(pattern),
                Some(position),
                "{pattern}"
            );
        }
    }

    #[test]
    fn counted_repeat_error_keeps_the_character_offset_from_the_scan() {
        for (pattern, position) in [
            ("😀猫{2,", 2),
            ("猫{2}😀{5,2}", 5),
            ("猫{}a{2,3}", 1),
            ("(?x)a{2 #comment\n}猫{}", 19),
            (r"\{[{}]猫{a{2}", 7),
            (r"\p{Greek}猫{4294967296}", 10),
        ] {
            let error = regex::Regex::new(pattern).unwrap_err();
            let enhanced = EnhancedRegexError::from_regex_error(&error, pattern, RegexFlavor::PCRE);
            assert!(
                matches!(enhanced.error_type, RegexErrorType::InvalidQuantifier {
                    position: Some(actual), ..
                } if actual == position),
                "{pattern}: {:?}",
                enhanced.error_type,
            );
        }
    }

    #[test]
    fn counted_repeat_errors_follow_verbose_escapes_and_word_boundaries() {
        for prefix in [
            r"(?x)\p {Greek}猫",
            r"(?x)\P {Greek}猫",
            r"(?x)\x {AF}猫",
            r"(?x)\u {00AF}猫",
            r"(?x)\U {000000AF}猫",
            r"(?x)\b{ start}猫",
            "(?x)\\p # before {\n{Gr # ignore } and {\neek}猫",
            "(?x)\\x{A # ignore } and {\nF}猫",
            "(?x)\\b{ # ignore } and {\nstart-half}猫",
            r"(?x:\p {Greek}[\u {AF}])😀猫",
            r"(?x)\b {2}猫",
            r"(?x)\b{ 2}猫",
            r"\b{start}\p{Greek}\x{AF}猫",
            r"(?x)(?-x:\p{Greek}\x{AF} #)猫",
        ] {
            assert!(regex::Regex::new(prefix).is_ok(), "{prefix:?}");
            for suffix in ["{}", "{2,", "{5,2}"] {
                let pattern = format!("{prefix}{suffix}");
                let error = regex::Regex::new(&pattern).unwrap_err();
                let enhanced =
                    EnhancedRegexError::from_regex_error(&error, &pattern, RegexFlavor::PCRE);
                assert!(
                    matches!(enhanced.error_type, RegexErrorType::InvalidQuantifier {
                        position: Some(actual), ..
                    } if actual == prefix.chars().count()),
                    "{pattern:?}: {:?}",
                    enhanced.error_type,
                );
            }
        }
    }

    #[test]
    fn open_repeat_after_comma_requires_immediate_brace_without_verbose_mode() {
        for space in [" ", "\t", "\u{2003}"] {
            for suffix in ["", "😀{}", "😀{5,2}", "😀{2,"] {
                for (prefix, position) in [("", 1), ("(?x)(?-x:", 10)] {
                    let end = if prefix.is_empty() { "" } else { ")" };
                    let pattern = format!("{prefix}猫{{2,{space}}}{end}{suffix}");
                    let error = regex::Regex::new(&pattern).unwrap_err();
                    let enhanced =
                        EnhancedRegexError::from_regex_error(&error, &pattern, RegexFlavor::PCRE);
                    assert!(
                        matches!(enhanced.error_type, RegexErrorType::InvalidQuantifier {
                            position: Some(actual), ..
                        } if actual == position),
                        "{pattern:?}: {:?}",
                        enhanced.error_type,
                    );
                }
            }
        }
        for prefix in ["a{2,}", "a{2, 3}", "(?x)a{2, }", "(?x:a{2,#c\n})"] {
            assert!(regex::Regex::new(prefix).is_ok(), "{prefix:?}");
            assert_eq!(find_invalid_quantifier(prefix), None, "{prefix:?}");
            assert_eq!(
                find_invalid_quantifier(&format!("{prefix}猫{{}}")),
                Some(prefix.chars().count() + 1),
                "{prefix:?}",
            );
        }
    }

    #[test]
    fn counted_repeat_errors_follow_class_ranges_and_nested_classes() {
        for prefix in [
            "[A-[]",
            "[A-[]猫",
            "[A-[]a{2}😀",
            "猫[A-[]",
            "[[A-[]]猫",
            "[[A-[]x]",
            "(?x)[A - []猫",
            "(?x:[A - [])猫",
            "(?x)[A- # ignored [ ]\n[]猫",
            "(?x)[A-#c\n]{}]猫",
            "(?x:[[A- # c\n]{}]])😀",
            "(?x)[A- ]猫",
            "(?x)[A- # ]\n]猫",
            "(?x)[!-#c\n-{}]猫",
            r"[\x41-[]",
            r"[\u{41}-[]",
            r"(?x)[\x 4 1 - []",
            "[[a-z]&&[^aeiou]]",
            "[a--[b]]",
            "[[:alpha:]]",
            "[[:alpha:][A-[]]",
            r"[A-\[]",
            r"[A\-\[]",
            "[--]",
            "[]A-[]",
            "[0-9A-[]",
        ] {
            assert!(regex::Regex::new(prefix).is_ok(), "{prefix:?}");
            for suffix in ["{}", "{2,", "{5,2}"] {
                let pattern = format!("{prefix}{suffix}");
                let error = regex::Regex::new(&pattern).unwrap_err();
                let enhanced =
                    EnhancedRegexError::from_regex_error(&error, &pattern, RegexFlavor::PCRE);
                assert!(
                    matches!(enhanced.error_type, RegexErrorType::InvalidQuantifier {
                        position: Some(actual), ..
                    } if actual == prefix.chars().count()),
                    "{pattern:?}: {:?}",
                    enhanced.error_type,
                );
            }
        }
    }

    #[test]
    fn counted_repeat_scan_handles_long_patterns_without_compilation() {
        let valid_prefix = "a{2,3}".repeat(32_000);
        assert_eq!(
            find_invalid_quantifier(&format!("{valid_prefix}猫{{2,")),
            Some(valid_prefix.len() + 1)
        );
        assert_eq!(
            find_invalid_quantifier(&format!("a{{{}", "0".repeat(200_000))),
            Some(1)
        );
        assert_eq!(
            find_invalid_quantifier(&format!("{}2,3}}", "a{".repeat(32_000))),
            Some(1)
        );
    }

    #[test]
    fn test_find_unclosed_delimiter() {
        assert_eq!(find_unclosed_delimiter("(foo", '(', ')'), Some(0));
        assert_eq!(find_unclosed_delimiter("(foo)(bar", '(', ')'), Some(5));
        assert_eq!(find_unclosed_delimiter("(foo)(bar)", '(', ')'), None);
    }

    #[test]
    fn test_display_formatting() {
        let pattern = r#"*"#;
        let err = regex::Regex::new(pattern).unwrap_err();
        let enhanced = EnhancedRegexError::from_regex_error(&err, pattern, RegexFlavor::PCRE);

        let display = enhanced.display();
        assert!(display.contains("Regex Error"));
        assert!(display.contains("Pattern:"));
        assert!(display.contains("Suggestion:"));
    }

    #[test]
    fn test_compile_regex_with_context_success() {
        let result = compile_regex_with_context(r#"foo.*bar"#, RegexFlavor::PCRE, false);
        assert!(result.is_ok());
    }

    #[test]
    fn test_compile_regex_with_context_failure() {
        let result = compile_regex_with_context(r#"*"#, RegexFlavor::PCRE, false);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("Regex Error"));
    }

    #[test]
    fn test_bre_mode_suggestions() {
        let pattern = r#"("#;
        let err = regex::Regex::new(pattern).unwrap_err();
        let enhanced = EnhancedRegexError::from_regex_error(&err, pattern, RegexFlavor::BRE);

        assert!(enhanced.suggestion.is_some());
        // The suggestion should mention the pattern and BRE mode
        let suggestion = enhanced.suggestion.unwrap();
        assert!(
            suggestion.contains("BRE mode")
                || suggestion.contains("-B")
                || suggestion.contains("(")
        );
    }
}
