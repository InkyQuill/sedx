//! BRE to PCRE Converter
//!
//! This module provides automatic conversion from Basic Regular Expressions (BRE)
//! to the syntax accepted by the current Rust regex backend.

/// Convert Basic Regular Expression (BRE) to Perl-Compatible Regular Expression (PCRE)
///
/// # Conversion Rules
///
/// - `\(` → `(` - Remove escape from opening parenthesis
/// - `\)` → `)` - Remove escape from closing parenthesis
/// - `\{` → `{` - Remove escape from opening brace
/// - `\}` → `}` - Remove escape from closing brace
/// - `\+` → `+` - Remove escape from plus quantifier
/// - `\?` → `?` - Remove escape from question mark
/// - `\|` → `|` - Remove escape from alternation
/// - Search backreferences stay intact so the backend can report them as unsupported.
/// - `\&` → `&` - Match a literal ampersand in a search pattern.
/// - Unescaped group, interval, alternation and quantifier punctuation is literal.
/// - Preserve the regex syntax within bracket expressions and doubled backslashes.
pub fn convert_bre_to_pcre(pattern: &str) -> String {
    convert_bre_pattern(pattern, None)
}

pub(crate) fn convert_bre_pattern(pattern: &str, delimiter: Option<char>) -> String {
    let mut result = String::with_capacity(pattern.len());
    let mut chars = pattern.char_indices();
    let mut class_end = 0;
    while let Some((pos, ch)) = chars.next() {
        let in_class = pos < class_end;
        match ch {
            '\\' => match chars.next() {
                Some((_, escaped)) if Some(escaped) == delimiter => {
                    // A quoted delimiter takes precedence over a BRE operator.
                    if in_class && escaped != '-' {
                        result.push_str(&regex::escape(escaped.encode_utf8(&mut [0; 4])));
                    } else {
                        // Within a class, a quoted '-' delimiter can still form a range.
                        if is_bre_operator(escaped) {
                            result.push('\\');
                        }
                        result.push(escaped);
                    }
                }
                Some((_, escaped)) if !in_class && is_bre_operator(escaped) => result.push(escaped),
                Some((_, '&')) if !in_class => result.push('&'),
                Some((_, escaped)) => {
                    result.push('\\');
                    result.push(escaped);
                }
                None => result.push('\\'),
            },
            '[' if !in_class => {
                class_end = pos + bracket_len(&pattern[pos..], true).unwrap_or(pattern.len() - pos);
                result.push(ch);
            }
            _ => {
                if !in_class && is_bre_operator(ch) {
                    result.push('\\');
                }
                result.push(ch);
            }
        }
    }
    result
}

fn is_bre_operator(ch: char) -> bool {
    matches!(ch, '+' | '?' | '|' | '(' | ')' | '{' | '}')
}

// Include the initial literal ']' and any POSIX bracket elements when
// finding the end of the outer expression.
pub(crate) fn bracket_len(input: &str, strict_posix: bool) -> Option<usize> {
    let mut body = input.strip_prefix('[')?;
    body = body.strip_prefix('^').unwrap_or(body);
    body = body.strip_prefix(']').unwrap_or(body);
    while let Some(ch) = body.chars().next() {
        body = &body[ch.len_utf8()..];
        match ch {
            ']' => return Some(input.len() - body.len()),
            // GNU sed reads backslashes as ordinary bracket members here.
            // Numeric and control escapes expand after field scanning.
            '[' if body.starts_with([':', '.', '=']) => {
                match posix_element_tail_len(body) {
                    Some(width) => body = &body[width..],
                    // Sed requires a terminator once a POSIX element starts.
                    None if strict_posix => return None,
                    None => (),
                }
            }
            _ => (),
        }
    }
    None
}

// Length of a POSIX bracket element after its opening '['.
pub(crate) fn posix_element_tail_len(tail: &str) -> Option<usize> {
    let terminator = match tail.as_bytes().first()? {
        b':' => ":]",
        b'.' => ".]",
        b'=' => "=]",
        _ => return None,
    };
    // The opening marker cannot also begin the terminator. For example,
    // the first ']' in "[.].]" is the collating symbol itself.
    tail[1..]
        .find(terminator)
        .map(|end| 1 + end + terminator.len())
}

/// Convert sed-style backreferences in replacement string to Rust regex style
///
/// # Conversion Rules
///
/// - `\0`..`\9` → `${0}`..`${9}` - Backreference conversion
/// - `$` → `$$` - Literal dollar in Rust regex replacement syntax
/// - `&` → `${0}` - Match reference
/// - `\&` → `&` - Literal ampersand
/// - `\\` remains `\\` - Escape processing happens after conversion
///
/// This is used separately from pattern conversion because replacement strings
/// have slightly different rules than patterns.
pub fn convert_sed_backreferences(replacement: &str) -> String {
    convert_replacement(replacement, false)
}

/// Default mode also supports Rust dollar references and the $& alias.
pub fn convert_pcre_replacement(replacement: &str) -> String {
    convert_replacement(replacement, true)
}

fn convert_replacement(replacement: &str, dollar_refs: bool) -> String {
    let mut result = String::with_capacity(replacement.len());
    let mut chars = replacement.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('&') => result.push('&'),
                Some('$') => result.push_str("$$"),
                Some(digit @ '0'..='9') => {
                    result.push_str("${");
                    result.push(digit);
                    result.push('}');
                }
                Some(other) => {
                    // The engine decodes newline and backslash escapes once.
                    result.push('\\');
                    result.push(other);
                }
                None => result.push('\\'),
            },
            '$' if dollar_refs => {
                result.push('$');
                match chars.peek().copied() {
                    Some('$') => {
                        chars.next();
                        result.push('$');
                        if chars.next_if_eq(&'&').is_some() {
                            result.push('&');
                        }
                    }
                    Some('&') => {
                        chars.next();
                        result.push('&');
                    }
                    Some('\\') if matches!(chars.clone().nth(1), Some('0'..='9' | '&' | '$')) => {
                        // This dollar is literal. Finish it before the next
                        // escape emits a literal character or a capture.
                        result.push('$');
                    }
                    _ => {}
                }
            }
            '$' => result.push_str("$$"),
            '&' => result.push_str("${0}"),
            _ => result.push(c),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Detect if a pattern is in Basic Regular Expression (BRE) format (test helper).
    fn is_bre_pattern(pattern: &str) -> bool {
        pattern.contains("\\(")
            || pattern.contains("\\)")
            || pattern.contains("\\{")
            || pattern.contains("\\}")
            || pattern.contains("\\+")
            || pattern.contains("\\?")
            || pattern.contains("\\|")
            || (pattern.contains("\\1")
                || pattern.contains("\\2")
                || pattern.contains("\\3")
                || pattern.contains("\\4")
                || pattern.contains("\\5")
                || pattern.contains("\\6")
                || pattern.contains("\\7")
                || pattern.contains("\\8")
                || pattern.contains("\\9"))
    }

    #[test]
    fn test_convert_parentheses() {
        assert_eq!(convert_bre_to_pcre(r#"\(foo\)"#), "(foo)");
        assert_eq!(convert_bre_to_pcre(r#"\(a\)\(b\)"#), "(a)(b)");
        assert_eq!(convert_bre_to_pcre(r#"foo\(bar\)"#), "foo(bar)");
    }

    #[test]
    fn test_convert_braces() {
        assert_eq!(convert_bre_to_pcre(r#"foo\{3\}"#), "foo{3}");
        assert_eq!(convert_bre_to_pcre(r#"\{3,5\}"#), "{3,5}");
    }

    #[test]
    fn test_convert_quantifiers() {
        assert_eq!(convert_bre_to_pcre(r#"foo\+"#), "foo+");
        assert_eq!(convert_bre_to_pcre(r#"foo\?"#), "foo?");
        assert_eq!(convert_bre_to_pcre(r#"foo\*"#), r#"foo\*"#); // \* is literal asterisk in both BRE and PCRE
    }

    #[test]
    fn test_convert_alternation() {
        assert_eq!(convert_bre_to_pcre(r#"foo\|bar"#), "foo|bar");
    }

    #[test]
    fn test_search_references_are_distinct_from_replacement_references() {
        assert_eq!(convert_bre_to_pcre(r#"\1"#), r#"\1"#);
        assert_eq!(convert_bre_to_pcre(r#"\2\1"#), r#"\2\1"#);
        assert_eq!(convert_bre_to_pcre(r#"\&"#), "&");
    }

    #[test]
    fn test_convert_backslash() {
        for text in [r"foo\", r"a\b", r"\\"] {
            let pattern = convert_bre_to_pcre(&text.replace('\\', r"\\"));
            assert!(regex::Regex::new(&pattern).unwrap().is_match(text));
        }
    }

    #[test]
    fn test_unescaped_bre_operators_are_literals() {
        assert_eq!(convert_bre_to_pcre(r#"(foo)"#), r"\(foo\)");
        assert_eq!(convert_bre_to_pcre(r#"foo+"#), r"foo\+");
        assert_eq!(convert_bre_to_pcre(r#"foo|bar"#), r"foo\|bar");
    }

    #[test]
    fn test_is_bre_pattern() {
        assert!(is_bre_pattern(r#"\(foo\)"#));
        assert!(is_bre_pattern(r#"foo\+"#));
        assert!(is_bre_pattern(r#"foo\{3\}"#));
        assert!(is_bre_pattern(r#"foo\|bar"#));
        assert!(is_bre_pattern(r#"\1"#));

        assert!(!is_bre_pattern(r#"(foo)"#));
        assert!(!is_bre_pattern(r#"foo+"#));
        assert!(!is_bre_pattern(r#"foo|bar"#));
    }

    #[test]
    fn test_convert_sed_backreferences() {
        assert_eq!(convert_sed_backreferences(r#"\1"#), "${1}");
        assert_eq!(convert_sed_backreferences(r#"\0"#), "${0}");
        assert_eq!(convert_sed_backreferences(r#"\2\1"#), "${2}${1}");
        assert_eq!(convert_sed_backreferences(r#"&"#), "${0}");
        assert_eq!(convert_sed_backreferences(r#"\&"#), "&");
        assert_eq!(convert_sed_backreferences(r#"\\"#), r#"\\"#);
        assert_eq!(convert_sed_backreferences(r#"\n"#), "\\n");
        assert_eq!(convert_sed_backreferences(r#"foo\1bar"#), "foo${1}bar");
        assert_eq!(convert_sed_backreferences(r#"$&"#), "$$${0}");
        assert_eq!(convert_sed_backreferences(r#"$$"#), "$$$$");
        assert_eq!(convert_sed_backreferences(r#"$$&"#), "$$$$${0}");
    }

    #[test]
    fn test_no_backreference_conversion() {
        assert_eq!(convert_sed_backreferences(r#"foo"#), "foo");
        assert_eq!(convert_sed_backreferences(r#"foo bar"#), "foo bar");
    }

    #[test]
    fn test_pcre_replacement_preserves_dollar_syntax() {
        assert_eq!(convert_pcre_replacement(r#"$1"#), "$1");
        assert_eq!(convert_pcre_replacement(r#"$&"#), "$&");
        assert_eq!(convert_pcre_replacement(r#"$$&"#), "$$&");
        assert_eq!(convert_pcre_replacement(r#"&"#), "${0}");
        assert_eq!(convert_pcre_replacement(r#"\&"#), "&");
        assert_eq!(convert_pcre_replacement(r#"\1"#), "${1}");
        assert_eq!(convert_pcre_replacement(r#"\1bar"#), "${1}bar");
        assert_eq!(convert_pcre_replacement(r#"$1bar"#), "$1bar");
    }

    #[test]
    fn test_complex_bre_pattern() {
        // BRE: \(foo\)\(bar\) \2\1
        // Search syntax: (foo)(bar) \2\1
        let bre_pattern = r#"\(foo\)\(bar\) \2\1"#;
        let pcre_pattern = convert_bre_to_pcre(bre_pattern);
        assert_eq!(pcre_pattern, r#"(foo)(bar) \2\1"#);
    }

    #[test]
    fn test_mixed_unescaped_bre_operators() {
        assert_eq!(convert_bre_to_pcre(r#"(foo|bar)+"#), r"\(foo\|bar\)\+");
        assert_eq!(convert_bre_to_pcre(r#"foo{3,5}"#), r"foo\{3,5\}");
    }

    // Additional comprehensive tests

    #[test]
    fn test_simple_patterns() {
        // Simple patterns should pass through unchanged
        assert_eq!(convert_bre_to_pcre("foo"), "foo");
        assert_eq!(convert_bre_to_pcre("bar123"), "bar123");
        assert_eq!(convert_bre_to_pcre("test_pattern"), "test_pattern");
        assert_eq!(convert_bre_to_pcre(""), "");
    }

    #[test]
    fn test_anchors() {
        // Anchors are the same in BRE and PCRE
        assert_eq!(convert_bre_to_pcre("^foo"), "^foo");
        assert_eq!(convert_bre_to_pcre("bar$"), "bar$");
        assert_eq!(convert_bre_to_pcre("^start$"), "^start$");
        assert_eq!(convert_bre_to_pcre(r#"\^foo"#), r#"\^foo"#); // Escaped anchor
    }

    #[test]
    fn test_character_classes() {
        // Character classes are the same in BRE and PCRE
        assert_eq!(convert_bre_to_pcre("[a-z]"), "[a-z]");
        assert_eq!(convert_bre_to_pcre("[A-Z0-9]"), "[A-Z0-9]");
        assert_eq!(convert_bre_to_pcre("[^abc]"), "[^abc]");
        assert_eq!(convert_bre_to_pcre("[[:alpha:]]"), "[[:alpha:]]");
        assert_eq!(convert_bre_to_pcre(r#"[a\]z]"#), r#"[a\]z]"#); // Escaped ] in char class
    }

    #[test]
    fn test_escaped_sequences() {
        // Various escape sequences
        assert_eq!(convert_bre_to_pcre(r#"\t"#), r#"\t"#); // Unknown escape, keep as-is
        assert_eq!(convert_bre_to_pcre(r#"\n"#), r#"\n"#); // Unknown escape, keep as-is
        assert_eq!(convert_bre_to_pcre(r#"\s"#), r#"\s"#); // Unknown escape, keep as-is
        assert_eq!(convert_bre_to_pcre(r#"\w"#), r#"\w"#); // Unknown escape, keep as-is
    }

    #[test]
    fn test_wildcard() {
        // Wildcard is the same in BRE and PCRE
        assert_eq!(convert_bre_to_pcre("f.o"), "f.o");
        assert_eq!(convert_bre_to_pcre(".*"), ".*");
        assert_eq!(convert_bre_to_pcre(r#"\.\*"#), r#"\.\*"#); // Escaped dot and star
    }

    #[test]
    fn test_complex_nested_patterns() {
        // Nested groups
        assert_eq!(convert_bre_to_pcre(r#"\(foo\(bar\)\)"#), "(foo(bar))");
        assert_eq!(convert_bre_to_pcre(r#"\(a\|\(b\|c\)\)"#), "(a|(b|c))");

        // Multiple groups with quantifiers
        assert_eq!(convert_bre_to_pcre(r#"\(foo\)\+"#), "(foo)+");
        assert_eq!(convert_bre_to_pcre(r#"\(bar\)\{2,5\}"#), "(bar){2,5}");

        // Complex BRE pattern: \(foo\)\{3\} \(bar\|baz\)
        assert_eq!(
            convert_bre_to_pcre(r#"\(foo\)\{3\} \(bar\|baz\)"#),
            r#"(foo){3} (bar|baz)"#
        );
    }

    #[test]
    fn test_multiple_backreferences_in_replacement() {
        // Multiple backreferences
        assert_eq!(convert_sed_backreferences(r#"\1\2\3"#), "${1}${2}${3}");
        assert_eq!(convert_sed_backreferences(r#"\0\1"#), "${0}${1}");
        assert_eq!(
            convert_sed_backreferences(r#"\9\8\7\6\5\4\3\2\1"#),
            "${9}${8}${7}${6}${5}${4}${3}${2}${1}"
        );

        // Backreferences with text
        assert_eq!(
            convert_sed_backreferences(r#"start\1middle\2end"#),
            "start${1}middle${2}end"
        );

        // Multiple consecutive same backreference
        assert_eq!(convert_sed_backreferences(r#"\1\1\1"#), "${1}${1}${1}");
    }

    #[test]
    fn test_match_reference_in_replacement() {
        assert_eq!(convert_sed_backreferences(r#"&"#), "${0}");
        assert_eq!(convert_sed_backreferences(r#"\&"#), "&");
        assert_eq!(convert_sed_backreferences(r#"foo&bar"#), "foo${0}bar");
        assert_eq!(convert_sed_backreferences(r#"foo\&bar"#), "foo&bar");
        assert_eq!(convert_sed_backreferences(r#"&&"#), "${0}${0}");
        assert_eq!(convert_sed_backreferences(r#"\1&\2"#), "${1}${0}${2}");
    }

    #[test]
    fn test_mixed_backreferences_and_text() {
        // Complex replacement patterns
        assert_eq!(
            convert_sed_backreferences(r#"prefix_\1_suffix"#),
            "prefix_${1}_suffix"
        );
        assert_eq!(
            convert_sed_backreferences(r#"Result: \1, \2"#),
            "Result: ${1}, ${2}"
        );
        assert_eq!(convert_sed_backreferences(r#"\1:&:\2"#), "${1}:${0}:${2}");
    }

    #[test]
    fn test_no_backreferences_in_text() {
        // Regular text without backreferences
        assert_eq!(convert_sed_backreferences("simple text"), "simple text");
        assert_eq!(convert_sed_backreferences("1234567890"), "1234567890");
        assert_eq!(convert_sed_backreferences("!@#$%^&*()"), "!@#$$%^${0}*()");
        assert_eq!(convert_sed_backreferences(""), "");
    }

    #[test]
    fn test_trailing_backslash_pattern() {
        // Trailing backslash should be preserved
        assert_eq!(convert_bre_to_pcre(r#"foo\"#), r#"foo\"#);
        assert_eq!(convert_bre_to_pcre(r#"\("#), r#"("#); // Just opening paren
        assert_eq!(convert_bre_to_pcre(r#"\"#), r#"\"#); // Just backslash
    }

    #[test]
    fn test_trailing_backslash_replacement() {
        // Trailing backslash in replacement
        assert_eq!(convert_sed_backreferences(r#"foo\"#), r#"foo\"#);
        assert_eq!(convert_sed_backreferences(r#"\"#), r#"\"#);
        assert_eq!(convert_sed_backreferences(r#"\1\"#), r#"${1}\"#);
    }

    #[test]
    fn test_double_backslash_conversion() {
        // A literal backslash must stay escaped until regex compilation.
        assert_eq!(convert_bre_to_pcre(r#"\\"#), r#"\\"#);
        assert_eq!(convert_bre_to_pcre(r#"foo\\bar"#), r#"foo\\bar"#);
        assert_eq!(convert_bre_to_pcre(r"\\("), r"\\\(");

        // Triple and quadruple backslash
        assert_eq!(convert_bre_to_pcre(r#"\\\"#), r#"\\\"#);
        assert_eq!(convert_bre_to_pcre(r#"\\\\"#), r#"\\\\"#);
    }

    #[test]
    fn test_double_backslash_replacement() {
        // Double backslashes are preserved for later replacement escape processing.
        assert_eq!(convert_sed_backreferences(r#"\\"#), r#"\\"#);
        assert_eq!(convert_sed_backreferences(r#"foo\\bar"#), r#"foo\\bar"#);
        assert_eq!(convert_sed_backreferences(r#"\1\\n"#), r#"${1}\\n"#);
    }

    #[test]
    fn test_alternation_patterns() {
        // Various alternation patterns
        assert_eq!(convert_bre_to_pcre(r#"foo\|bar"#), "foo|bar");
        // Note: \baz gets \b converted (unknown escape) and then literal baz
        assert_eq!(
            convert_bre_to_pcre(r#"\(foo\|bar\|\baz\)"#),
            r#"(foo|bar|\baz)"#
        );
        assert_eq!(convert_bre_to_pcre(r#"a\|b\|c"#), "a|b|c");
        // Clean alternation with escaped bars only
        assert_eq!(convert_bre_to_pcre(r#"\(foo\|bar\)\+"#), "(foo|bar)+");
    }

    #[test]
    fn test_repetition_quantifiers() {
        // All BRE quantifiers
        assert_eq!(convert_bre_to_pcre(r#"foo\+"#), "foo+");
        assert_eq!(convert_bre_to_pcre(r#"foo\?"#), "foo?");
        assert_eq!(convert_bre_to_pcre(r#"foo\{3\}"#), "foo{3}");
        assert_eq!(convert_bre_to_pcre(r#"foo\{3,5\}"#), "foo{3,5}");
        assert_eq!(convert_bre_to_pcre(r#"foo\{3,\}"#), "foo{3,}");
        assert_eq!(convert_bre_to_pcre(r#"foo\{,5\}"#), "foo{,5}");

        // Escaped quantifiers remain escaped (literal)
        assert_eq!(convert_bre_to_pcre(r#"foo\*"#), r#"foo\*"#);
    }

    #[test]
    fn test_grouped_commands() {
        // BRE patterns commonly used with grouped commands
        assert_eq!(convert_bre_to_pcre(r#"/foo\|bar/"#), r#"/foo|bar/"#);
        assert_eq!(convert_bre_to_pcre(r#"\(test\).*\1"#), r#"(test).*\1"#);
    }

    #[test]
    fn test_digit_backreferences_in_pattern() {
        // Leave search references intact so the compiler can reject unsupported syntax.
        assert_eq!(convert_bre_to_pcre(r#"\1"#), r#"\1"#);
        assert_eq!(convert_bre_to_pcre(r#"\2"#), r#"\2"#);
        assert_eq!(convert_bre_to_pcre(r#"\9"#), r#"\9"#);

        // Digits following backslash that aren't backreferences
        assert_eq!(convert_bre_to_pcre(r#"\0"#), r#"\0"#); // \0 is not a backreference
    }

    #[test]
    fn test_special_characters_preserved() {
        // Characters that should remain unchanged
        assert_eq!(convert_bre_to_pcre(r#"."#), ".");
        assert_eq!(convert_bre_to_pcre(r#"*"#), "*");
        assert_eq!(convert_bre_to_pcre(r#"^"#), "^");
        assert_eq!(convert_bre_to_pcre(r#"$"#), "$");
        assert_eq!(convert_bre_to_pcre(r#"["#), "[");
        assert_eq!(convert_bre_to_pcre(r#"]"#), "]");
    }

    #[test]
    fn test_newline_escape_at_end() {
        // \n at end of pattern is literal newline escape
        assert_eq!(convert_bre_to_pcre(r#"foo\n"#), r#"foo\n"#);
        assert_eq!(convert_bre_to_pcre(r#"\n"#), r#"\n"#);
    }

    #[test]
    fn test_empty_groups() {
        // Empty or simple groups
        assert_eq!(convert_bre_to_pcre(r#"\(\)"#), "()");
        assert_eq!(convert_bre_to_pcre(r#"\(\+\)"#), "(+)");
    }

    #[test]
    fn test_unicode_patterns() {
        // Unicode characters should pass through
        assert_eq!(convert_bre_to_pcre("föö"), "föö");
        assert_eq!(convert_bre_to_pcre(r#"\(日本語\)"#), "(日本語)");
        assert_eq!(convert_bre_to_pcre("test_测试"), "test_测试");
    }
}
