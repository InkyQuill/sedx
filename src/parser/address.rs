use crate::command::Address;
use crate::parser::errors::format_parse_error;
use anyhow::{Result, anyhow, bail};

/// Parse an optional address range (e.g., "1,5", "/foo/", "10", etc.)
/// Returns None if no address (applies to all lines)
/// Returns Some((start, end)) if address or range specified
#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_optional_range(addr_part: &str) -> Result<Option<(Address, Address)>> {
    parse_range(addr_part, false)
}

pub(super) fn parse_range(addr_part: &str, sed: bool) -> Result<Option<(Address, Address)>> {
    let addr_part = addr_part.trim_start();

    if addr_part.is_empty() {
        return Ok(None); // No address = applies to all lines
    }

    if let (_, Some(comma_pos)) = scan_prefix(addr_part, sed)? {
        // Range: addr1,addr2
        let start = &addr_part[..comma_pos];
        let end = addr_part[comma_pos + 1..].trim_start();

        // Chunk 8: Check if end has relative offset (+N or -N)
        if end.starts_with('+') || end.starts_with('-') {
            // Relative range: /pattern/,+5 or 10,+3
            let start_addr = parse_address_for(start, sed)?;

            // Parse the offset
            let offset_str = end[1..].trim_end(); // Skip +/-
            let offset: isize = offset_str.parse().map_err(|_| {
                anyhow!(
                    "{}",
                    format_parse_error(
                        end,
                        None,
                        &format!("invalid relative offset '{}'", end),
                        Some("Relative offset format: start,+N or start,-N\nExample: /pattern/,+5  - 5 lines after pattern\n         10,-3       - 3 lines before line 10"),
                    )
                )
            })?;

            let end_addr = Address::Relative {
                base: Box::new(start_addr.clone()),
                offset,
            };

            return Ok(Some((start_addr, end_addr)));
        }

        // Normal range
        let start_addr = parse_address_for(start, sed)?;
        let end_addr = parse_address_with_pattern(end, true, sed)?;
        return Ok(Some((start_addr, end_addr)));
    }

    // Single address
    let addr = parse_address_for(addr_part, sed)?;
    Ok(Some((addr.clone(), addr)))
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_address(addr: &str) -> Result<Address> {
    parse_address_for(addr, false)
}

pub(super) fn parse_address_for(addr: &str, sed: bool) -> Result<Address> {
    parse_address_with_pattern(addr, false, sed)
}

fn parse_address_with_pattern(addr: &str, range_end: bool, sed: bool) -> Result<Address> {
    // Trailing whitespace may be the closing delimiter of a pattern address.
    let addr = addr.trim_start();

    // Empty address (not valid in our context)
    if addr.is_empty() {
        return Err(anyhow!("Empty address"));
    }

    let (address, suffix) = if let Some((delimiter, field_start)) = pattern_opener(addr) {
        let field = &addr[field_start..];
        let close = pattern_close(field, delimiter, sed)?;
        let source = &field[..close];
        let sed_source = super::unquote_field(source, delimiter, true);
        let suffix = &field[close + delimiter.len_utf8()..];
        let rest = suffix.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, 'I' | 'M'));
        let modifiers = suffix[..suffix.len() - rest.len()].trim();
        let address =
            if sed || !modifiers.is_empty() || delimiter.is_ascii() && source != sed_source {
                Address::Regex {
                    source: source.to_owned(),
                    sed_source,
                    case_insensitive: modifiers.contains('I'),
                    multiline: modifiers.contains('M'),
                    range_end,
                    occurrence: Default::default(),
                }
            } else if range_end {
                Address::RangeEndPattern(source.to_owned())
            } else {
                Address::Pattern(source.to_owned())
            };
        (address, rest)
    } else {
        let inner = addr.trim_end_matches(|ch: char| ch == '!' || ch.is_whitespace());
        (parse_non_pattern_address(inner)?, &addr[inner.len()..])
    };
    if !suffix.chars().all(|ch| ch == '!' || ch.is_whitespace()) {
        bail!(
            "unexpected trailing content after pattern address: {}",
            suffix.trim()
        );
    }
    let count = suffix.matches('!').count();
    if count > super::MAX_NESTING {
        bail!("too many address negations");
    }
    Ok((0..count).fold(address, |inner, _| Address::Negated(Box::new(inner))))
}

fn parse_non_pattern_address(addr: &str) -> Result<Address> {
    // Special address: 0 (for first-match substitution)
    if addr == "0" {
        return Ok(Address::FirstLine);
    }

    // Special address: $ (last line)
    if addr == "$" {
        return Ok(Address::LastLine);
    }

    // Chunk 8: Stepping address: 1~2 (every 2nd line starting from line 1)
    if let Some(tilde_pos) = addr.find('~') {
        let start_str = &addr[..tilde_pos];
        let step_str = &addr[tilde_pos + 1..];

        let start: usize = start_str.parse().map_err(|_| {
            anyhow!(
                "{}",
                format_parse_error(
                    addr,
                    Some(tilde_pos),
                    &format!("invalid step start '{}'", start_str),
                    Some("Step format: start~step\nExample: 1~2  - every 2nd line starting from line 1\n         10~5 - every 5th line starting from line 10"),
                )
            )
        })?;
        let step: usize = step_str.parse().map_err(|_| {
            anyhow!(
                "{}",
                format_parse_error(
                    addr,
                    Some(tilde_pos + 1),
                    &format!("invalid step value '{}'", step_str),
                    Some("Step format: start~step\nThe step value must be a positive integer.\nExample: 1~2 or 10~5"),
                )
            )
        })?;

        if step == 0 {
            bail!(
                "{}",
                format_parse_error(
                    addr,
                    Some(tilde_pos + 1),
                    "step value cannot be zero",
                    Some(
                        "Use a positive integer for the step value.\nExample: 1~1 (every line) or 1~2 (every other line)"
                    ),
                )
            );
        }

        return Ok(Address::Step { start, step });
    }

    // Line number
    if let Ok(num) = addr.parse::<usize>() {
        return Ok(Address::LineNumber(num));
    }

    // Pattern missing opening slash
    if addr.ends_with('/') && !addr.starts_with('/') {
        return Err(anyhow!(
            "{}",
            format_parse_error(
                addr,
                Some(0),
                "pattern address is missing opening '/'",
                Some(
                    "Pattern addresses must be enclosed in slashes:\n  /pattern/\n  /^hello/\n  /goodbye$/"
                ),
            )
        ));
    }

    Err(anyhow!(
        "{}",
        format_parse_error(
            addr,
            None,
            &format!("invalid address '{}'", addr),
            Some(
                "Valid address formats:\n  - Line number: 5, 10, 42\n  - Last line: $\n  - Pattern: /regex/\n  - Range: 1,10 or /start/,/end/\n  - Stepping: 1~2 (every 2nd line)\n  - Relative: /pat/,+5 (5 lines after pattern match)"
            ),
        )
    ))
}

// Scan the address prefix and record its first structural comma.
pub(super) fn scan_address_prefix(input: &str) -> Result<(usize, Option<usize>)> {
    scan_prefix(input, false)
}

pub(super) fn scan_prefix(input: &str, sed: bool) -> Result<(usize, Option<usize>)> {
    scan_prefix_with_modifiers(input, sed, false)
}

pub(super) fn scan_prefix_with_modifiers(
    input: &str,
    sed: bool,
    reject_modern_modifiers: bool,
) -> Result<(usize, Option<usize>)> {
    let mut pos = 0;
    let mut comma = None;
    let mut negated = false;
    while let Some(ch) = input[pos..].chars().next() {
        if let Some((delimiter, field_start)) = pattern_opener(&input[pos..]) {
            if sed && !delimiter.is_ascii() {
                bail!("delimiter character is not a single-byte character");
            }
            pos += field_start;
            pos += pattern_close(&input[pos..], delimiter, sed)? + delimiter.len_utf8();
            if reject_modern_modifiers && input[pos..].trim_start().starts_with(['I', 'M']) {
                bail!("address modifiers require BRE or ERE mode");
            }
            pos = input.len()
                - input[pos..]
                    .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, 'I' | 'M'))
                    .len();
        } else if ch == '\\' {
            bail!("missing custom delimiter after backslash in pattern address");
        } else if ch.is_ascii_digit() || ch.is_whitespace() || "$~!,+-".contains(ch) {
            if ch == '!' && sed {
                if negated {
                    bail!("multiple address negations");
                }
                negated = true;
            }
            if ch == ',' {
                comma.get_or_insert(pos);
            }
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    Ok((pos, comma))
}

fn pattern_opener(input: &str) -> Option<(char, usize)> {
    if input.starts_with('/') {
        Some(('/', 1))
    } else {
        let delimiter = input.strip_prefix('\\')?.chars().next()?;
        Some((delimiter, 1 + delimiter.len_utf8()))
    }
}

fn pattern_close(field: &str, delimiter: char, sed: bool) -> Result<usize> {
    super::find_field_end(field, delimiter, true, sed)
        .ok_or_else(|| anyhow!("pattern address is missing closing '{delimiter}'"))
}
