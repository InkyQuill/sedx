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

enum ParsedAddress {
    Single(Address),
    Pair(Address, Address),
}

pub(super) fn parse_range(addr_part: &str, sed: bool) -> Result<Option<(Address, Address)>> {
    Ok(
        parse_address_list(addr_part, sed, false)?.map(|address| match address {
            ParsedAddress::Single(address) => (address.clone(), address),
            ParsedAddress::Pair(start, end) if start == end => {
                (start, Address::RangeEnd(Box::new(end)))
            }
            ParsedAddress::Pair(start, end) => (start, end),
        }),
    )
}

// The public command representation has single address fields for several
// commands that GNU sed permits to take a pair.
pub(super) fn parse_address_field(
    input: &str,
    sed: bool,
    allow_zero: bool,
) -> Result<Option<Address>> {
    Ok(
        parse_address_list(input, sed, allow_zero)?.map(|address| match address {
            ParsedAddress::Single(address) => address,
            ParsedAddress::Pair(start, end) => Address::Pair(Box::new(start), Box::new(end)),
        }),
    )
}

fn parse_address_list(
    addr_part: &str,
    sed: bool,
    allow_zero: bool,
) -> Result<Option<ParsedAddress>> {
    let addr_part = addr_part.trim_start_matches(|c| address_space(c, sed));

    if addr_part.is_empty() {
        return Ok(None); // No address = applies to all lines
    }

    if let (_, Some(comma_pos)) = scan_prefix(addr_part, sed)? {
        let start = parse_address_with_pattern(&addr_part[..comma_pos], false, sed)?;
        let end = addr_part[comma_pos + 1..].trim_start_matches(|c| address_space(c, sed));
        if matches!(start, Address::Negated(_)) {
            bail!("negation must follow the address range");
        }
        if end.starts_with('!') {
            bail!("missing second address before negation");
        }
        let end = parse_address_with_pattern(end, true, sed)?;
        if matches!(start, Address::FirstLine) && unnegated(&end).pattern().is_none() {
            bail!("line address 0 requires a regular expression as its second address");
        }
        return Ok(Some(ParsedAddress::Pair(start, end)));
    }

    // Single address
    let addr = parse_address_with_pattern(addr_part, false, sed)?;
    if matches!(unnegated(&addr), Address::FirstLine)
        && (!allow_zero || !matches!(addr, Address::FirstLine))
    {
        bail!("invalid usage of line address 0");
    }
    Ok(Some(ParsedAddress::Single(addr)))
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_address(addr: &str) -> Result<Address> {
    parse_address_for(addr, false)
}

pub(super) fn parse_address_for(addr: &str, sed: bool) -> Result<Address> {
    let address = parse_address_with_pattern(addr, false, sed)?;
    if matches!(unnegated(&address), Address::FirstLine) {
        bail!("invalid usage of line address 0");
    }
    Ok(address)
}

fn parse_address_with_pattern(addr: &str, range_end: bool, sed: bool) -> Result<Address> {
    // Trailing whitespace may be the closing delimiter of a pattern address.
    let addr = addr.trim_start_matches(|c| address_space(c, sed));

    // Empty address (not valid in our context)
    if addr.is_empty() {
        return Err(anyhow!("Empty address"));
    }

    let (address, suffix) = if let Some((delimiter, field_start)) = pattern_opener(addr) {
        let field = &addr[field_start..];
        let close = pattern_close(field, delimiter, sed)?;
        let source = &field[..close];
        let sed_source = super::unquote_field(source, delimiter, super::FieldKind::Pattern);
        let suffix = &field[close + delimiter.len_utf8()..];
        let rest =
            suffix.trim_start_matches(|c: char| address_space(c, sed) || matches!(c, 'I' | 'M'));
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
        let inner = addr.trim_end_matches(|ch: char| ch == '!' || address_space(ch, sed));
        let address = if inner.is_empty() && addr.starts_with('!') {
            Address::Any
        } else {
            parse_non_pattern_address(inner, range_end, sed)?
        };
        (address, &addr[inner.len()..])
    };
    negate(address, suffix)
}

fn unnegated(mut address: &Address) -> &Address {
    while let Address::Negated(inner) = address {
        address = inner;
    }
    address
}

fn negate(address: Address, suffix: &str) -> Result<Address> {
    if !suffix.chars().all(|ch| ch == '!' || ch.is_whitespace()) {
        bail!(
            "unexpected trailing content after pattern address: {}",
            suffix.trim()
        );
    }
    match suffix.matches('!').count() {
        0 => Ok(address),
        1 => Ok(Address::Negated(Box::new(address))),
        _ => bail!("multiple address negations"),
    }
}

fn parse_non_pattern_address(addr: &str, range_end: bool, sed: bool) -> Result<Address> {
    if let Some(prefix @ ('+' | '~')) = addr.chars().next() {
        let digits = addr[1..].trim_start_matches(|c| address_space(c, sed));
        let step = if digits.is_empty() {
            0
        } else {
            parse_sed_number(digits)?
        };
        if step == 0 {
            return Ok(Address::Any);
        }
        if !range_end {
            bail!("invalid relative address {addr:?}");
        }
        return Ok(match prefix {
            '+' => Address::Offset(step),
            _ => Address::NextMultiple(step),
        });
    }

    // Special address: $ (last line)
    if addr == "$" {
        return Ok(Address::LastLine);
    }

    // Chunk 8: Stepping address: 1~2 (every 2nd line starting from line 1)
    if let Some(tilde_pos) = addr.find('~') {
        let start_str = addr[..tilde_pos].trim_end_matches(|c| address_space(c, sed));
        let step_str = addr[tilde_pos + 1..].trim_start_matches(|c| address_space(c, sed));

        let start = parse_sed_number(start_str)?;
        let step = if step_str.is_empty() {
            0
        } else {
            parse_sed_number(step_str)?
        };
        return Ok(if step == 0 {
            numeric_address(start, range_end)
        } else {
            Address::Step { start, step }
        });
    }

    if !addr.is_empty() && addr.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(numeric_address(parse_sed_number(addr)?, range_end));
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

fn numeric_address(number: usize, range_end: bool) -> Address {
    match (number, range_end) {
        (0, false) => Address::FirstLine,
        _ => Address::LineNumber(number),
    }
}

fn parse_sed_number(digits: &str) -> Result<usize> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("invalid address number {digits:?}");
    }
    Ok(digits
        .bytes()
        .fold(0_usize, |number, digit| {
            number
                .saturating_mul(10)
                .saturating_add(usize::from(digit - b'0'))
        })
        .min(isize::MAX as usize))
}

fn address_space(ch: char, sed: bool) -> bool {
    if sed {
        matches!(ch, ' ' | '\t')
    } else {
        ch.is_whitespace()
    }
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
                    .trim_start_matches(|c: char| address_space(c, sed) || matches!(c, 'I' | 'M'))
                    .len();
        } else if ch == '\\' {
            bail!("missing custom delimiter after backslash in pattern address");
        } else if ch.is_ascii_digit() || address_space(ch, sed) || "$~!,+-".contains(ch) {
            if ch == '!' {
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
