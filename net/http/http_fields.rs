// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! HTTP/1 field grammar. All offsets are into the caller's original bytes.
//! Even apparently textual fields may contain non-UTF-8 data.

use std::collections::HashSet;
use std::ops::Range;

#[cxx::bridge(namespace = "net::http_fields")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    struct Bounds {
        begin: usize,
        end: usize,
    }

    struct Header {
        found: bool,
        name: Bounds,
        value: Bounds,
    }

    struct Unquoted {
        valid: bool,
        bytes: Vec<u8>,
    }

    struct Parameter {
        valid: bool,
        name: Bounds,
        has_value: bool,
        raw: Bounds,
        quoted: bool,
        decoded: Vec<u8>,
    }

    struct Coding {
        bytes: Vec<u8>,
    }

    struct Codings {
        replace: bool,
        valid: bool,
        entries: Vec<Coding>,
    }

    enum Validator {
        None,
        Present,
        CheckModified,
    }

    extern "Rust" {
        fn trim(input: &[u8], begin: usize, end: usize) -> Bounds;
        fn token_byte(byte: u8) -> bool;
        fn is_token(input: &[u8]) -> bool;
        fn is_parm_name(input: &[u8]) -> bool;
        fn valid_value(input: &[u8]) -> bool;
        fn non_coalescing(name: &[u8]) -> bool;
        fn safe_method(method: &[u8]) -> bool;
        fn idempotent_method(method: &[u8]) -> bool;
        fn safe_header(name: &[u8], value: &[u8]) -> bool;
        fn read_header(input: &[u8], delimiters: &[u8], cursor: &mut usize) -> Header;
        fn read_value(
            input: &[u8],
            delimiter: u8,
            ignore_empty: bool,
            cursor: &mut usize,
        ) -> Bounds;
        fn parse_parameter(input: &[u8], optional: bool, strict: bool) -> Parameter;
        fn unquote(input: &[u8], strict: bool) -> Unquoted;
        fn quote(input: &[u8]) -> Vec<u8>;
        fn assemble(input: &[u8]) -> Vec<u8>;
        fn disassemble(input: &[u8]) -> Vec<u8>;
        fn request_line(method: &[u8], target: &[u8]) -> Vec<u8>;
        fn parse_codings(input: &[u8], accept: bool) -> Codings;
        fn expand_languages(input: &[u8]) -> Vec<u8>;
        fn language_header(input: &[u8]) -> Vec<u8>;
        fn validator(major: u16, minor: u16, etag: &[u8], strong: bool) -> Validator;
        fn strong_date_validator(age_us: i64) -> bool;
        fn http_date(
            year: i32,
            month: i32,
            weekday: i32,
            day: i32,
            hour: i32,
            minute: i32,
            second: i32,
        ) -> String;
    }
}

use ffi::{Bounds, Coding, Codings, Header, Parameter, Unquoted, Validator};

const END: usize = usize::MAX;

impl From<Range<usize>> for Bounds {
    fn from(range: Range<usize>) -> Self {
        Self { begin: range.start, end: range.end }
    }
}

fn lws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn trimmed(input: &[u8], mut range: Range<usize>) -> Range<usize> {
    while range.start < range.end && lws(input[range.start]) {
        range.start += 1;
    }
    while range.end > range.start && lws(input[range.end - 1]) {
        range.end -= 1;
    }
    range
}

pub(crate) fn trim_lws(input: &[u8]) -> &[u8] {
    &input[trimmed(input, 0..input.len())]
}

fn trim(input: &[u8], begin: usize, end: usize) -> Bounds {
    if end > input.len() || begin >= end {
        return Bounds { begin, end };
    }
    trimmed(input, begin..end).into()
}

fn token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_|~\x60".contains(&byte)
}

pub(crate) fn is_token(input: &[u8]) -> bool {
    !input.is_empty() && input.iter().copied().all(token_byte)
}

fn is_parm_name(input: &[u8]) -> bool {
    !input.is_empty() && input.iter().all(|&b| token_byte(b) && !matches!(b, b'*' | b'\'' | b'%'))
}

fn valid_value(input: &[u8]) -> bool {
    !input.iter().any(|b| matches!(b, 0 | b'\r' | b'\n'))
}

fn in_list(input: &[u8], items: &[&[u8]]) -> bool {
    items.iter().any(|item| input.eq_ignore_ascii_case(item))
}

pub(crate) fn non_coalescing(name: &[u8]) -> bool {
    in_list(
        name,
        &[
            b"date",
            b"expires",
            b"last-modified",
            b"location",
            b"retry-after",
            b"set-cookie",
            b"www-authenticate",
            b"proxy-authenticate",
            b"strict-transport-security",
        ],
    )
}

fn safe_method(method: &[u8]) -> bool {
    matches!(method, b"GET" | b"HEAD" | b"OPTIONS" | b"TRACE")
}

fn idempotent_method(method: &[u8]) -> bool {
    safe_method(method) || matches!(method, b"PUT" | b"DELETE")
}

fn safe_header(name: &[u8], value: &[u8]) -> bool {
    // User-Agent remains forbidden for compatibility with Chromium's Fetch policy.
    if name.get(..6).is_some_and(|s| s.eq_ignore_ascii_case(b"proxy-"))
        || name.get(..4).is_some_and(|s| s.eq_ignore_ascii_case(b"sec-"))
        || in_list(
            name,
            &[
                b"accept-charset",
                b"accept-encoding",
                b"access-control-request-headers",
                b"access-control-request-method",
                b"connection",
                b"content-length",
                b"cookie",
                b"cookie2",
                b"date",
                b"dnt",
                b"expect",
                b"host",
                b"keep-alive",
                b"origin",
                b"referer",
                b"set-cookie",
                b"te",
                b"trailer",
                b"transfer-encoding",
                b"upgrade",
                b"user-agent",
                b"via",
            ],
        )
    {
        return false;
    }
    if in_list(name, &[b"x-http-method", b"x-http-method-override", b"x-method-override"]) {
        let mut cursor = 0;
        while let Some(range) = next_value(value, b',', true, &mut cursor) {
            if in_list(&value[range], &[b"connect", b"trace", b"track"]) {
                return false;
            }
        }
    }
    true
}

// Delimiters are a set of bytes. Skipping leading empty lines must not turn a
// line that begins with whitespace into a valid field.
pub(crate) fn next_header(
    input: &[u8],
    delimiters: &[u8],
    cursor: &mut usize,
) -> Option<(Range<usize>, Range<usize>)> {
    while *cursor < input.len() {
        let start = *cursor;
        let end = input[start..]
            .iter()
            .position(|b| delimiters.contains(b))
            .map_or(input.len(), |i| start + i);
        *cursor = if end == input.len() { END } else { end + 1 };
        let line = &input[start..end];
        let Some(colon) = line.iter().position(|&b| b == b':') else { continue };
        if colon == 0 || lws(line[0]) {
            continue;
        }
        let name = trimmed(input, start..start + colon);
        if is_token(&input[name.clone()]) {
            return Some((name, trimmed(input, start + colon + 1..end)));
        }
    }
    *cursor = END;
    None
}

fn read_header(input: &[u8], delimiters: &[u8], cursor: &mut usize) -> Header {
    match next_header(input, delimiters, cursor) {
        Some((name, value)) => Header { found: true, name: name.into(), value: value.into() },
        None => Header { found: false, name: (0..0).into(), value: (0..0).into() },
    }
}

// cursor == input.len() represents one final empty field after a delimiter.
// END distinguishes it from an exhausted iterator. A backslash only has
// special meaning inside double quotes, including in an unterminated value.
pub(crate) fn next_value(
    input: &[u8],
    delimiter: u8,
    ignore_empty: bool,
    cursor: &mut usize,
) -> Option<Range<usize>> {
    while *cursor <= input.len() {
        let start = *cursor;
        let mut end = start;
        let mut quoted = false;
        while end < input.len() {
            let b = input[end];
            if !quoted && b == delimiter {
                break;
            }
            if quoted && b == b'\\' && end + 1 < input.len() {
                end += 1;
            } else if b == b'"' {
                quoted = !quoted;
            }
            end += 1;
        }
        *cursor = if end == input.len() { END } else { end + 1 };
        let value = trimmed(input, start..end);
        if !ignore_empty || !value.is_empty() {
            return Some(value);
        }
    }
    None
}

fn read_value(input: &[u8], delimiter: u8, ignore_empty: bool, cursor: &mut usize) -> Bounds {
    next_value(input, delimiter, ignore_empty, cursor).unwrap_or(END..END).into()
}

fn decode_quoted(input: &[u8], strict: bool) -> Option<Vec<u8>> {
    let inner = input.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    let mut result = Vec::with_capacity(inner.len());
    let mut escaped = false;
    for &byte in inner {
        if !escaped && byte == b'\\' {
            escaped = true;
            continue;
        }
        if strict && !escaped && byte == b'"' {
            return None;
        }
        escaped = false;
        result.push(byte);
    }
    // A dangling backslash is silently dropped in permissive mode.
    if strict && escaped {
        None
    } else {
        Some(result)
    }
}

fn unquote(input: &[u8], strict: bool) -> Unquoted {
    match decode_quoted(input, strict) {
        Some(bytes) => Unquoted { valid: true, bytes },
        None => Unquoted { valid: false, bytes: Vec::new() },
    }
}

pub(crate) fn append_quoted(out: &mut Vec<u8>, input: &[u8]) {
    out.push(b'"');
    for &b in input {
        if matches!(b, b'"' | b'\\') {
            out.push(b'\\');
        }
        out.push(b);
    }
    out.push(b'"');
}

fn quote(input: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(input.len() + 2);
    append_quoted(&mut result, input);
    result
}

fn parse_parameter(input: &[u8], optional: bool, strict: bool) -> Parameter {
    let mut result = Parameter {
        valid: false,
        name: (0..0).into(),
        has_value: false,
        raw: (0..0).into(),
        quoted: false,
        decoded: Vec::new(),
    };
    let Some(equals) = input.iter().position(|&b| b == b'=') else {
        result.valid = optional;
        result.name = trimmed(input, 0..input.len()).into();
        return result;
    };
    if equals == 0 || input[..equals].contains(&b'"') {
        return result;
    }
    result.name = trimmed(input, 0..equals).into();
    result.has_value = true;
    let mut raw = trimmed(input, equals + 1..input.len());
    if raw.is_empty() {
        return result;
    }
    if input[raw.start] == b'"' {
        if let Some(decoded) = decode_quoted(&input[raw.clone()], strict) {
            result.quoted = true;
            result.decoded = decoded;
        } else if strict {
            return result;
        } else {
            // Recover from a missing final quote without unescaping the rest.
            raw.start += 1;
        }
    }
    result.raw = raw.into();
    result.valid = true;
    result
}

// The callback borrows decoded bytes only for the current pair. As in the
// public iterator, stop at the first malformed pair or early decision.
pub(crate) fn visit_parameters(input: &[u8], mut visit: impl FnMut(&[u8], &[u8]) -> bool) -> bool {
    let mut cursor = 0;
    while let Some(range) = next_value(input, b',', true, &mut cursor) {
        let pair = &input[range];
        let param = parse_parameter(pair, false, false);
        if !param.valid {
            return false;
        }
        let name = &pair[param.name.begin..param.name.end];
        let value =
            if param.quoted { &param.decoded[..] } else { &pair[param.raw.begin..param.raw.end] };
        if !visit(name, value) {
            return false;
        }
    }
    true
}

fn assemble(input: &[u8]) -> Vec<u8> {
    let start = super::status_start(input);
    let input = input.get(start..).unwrap_or(input);
    let mut lines = input.split(|b| matches!(b, b'\r' | b'\n'));
    let mut result = Vec::with_capacity(input.len() + 2);
    let status = lines.next().unwrap_or_default();
    result.extend(status.iter().copied().filter(|&b| b != 0));
    let mut continuable = false;
    for line in lines.filter(|s| !s.is_empty()) {
        if continuable && lws(line[0]) {
            result.push(b' ');
            result.extend(line.iter().copied().skip_while(|&b| lws(b)).filter(|&b| b != 0));
        } else {
            // Decide whether the original line can be continued before removing
            // embedded NULs. Only generated NULs may become line terminators.
            continuable = !lws(line[0]) && line[0] != b':' && line.contains(&b':');
            result.push(0);
            result.extend(line.iter().copied().filter(|&b| b != 0));
        }
    }
    result.extend_from_slice(b"\0\0");
    result
}

fn disassemble(input: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(input.len() + 2);
    for line in input.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        result.extend_from_slice(line);
        result.extend_from_slice(b"\r\n");
    }
    result.extend_from_slice(b"\r\n");
    result
}

fn request_line(method: &[u8], target: &[u8]) -> Vec<u8> {
    [method, b" ", target, b" HTTP/1.1\r\n"].concat()
}

fn quality(params: &[u8]) -> Option<bool> {
    let equals = params.iter().position(|&b| b == b'=')?;
    if !trim_lws(&params[..equals]).eq_ignore_ascii_case(b"q") {
        return None;
    }
    let q = trim_lws(&params[equals + 1..]);
    match q {
        [b'1', ..] if b"1.000".starts_with(q) => Some(true),
        b"0" => Some(false),
        [b'0', b'.', digits @ ..]
            if (1..=3).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit) =>
        {
            Some(digits.iter().any(|&b| b != b'0'))
        }
        _ => None,
    }
}

fn parse_codings(input: &[u8], accept: bool) -> Codings {
    // The global syntax check leaves the caller's set untouched. A later
    // malformed entry leaves all preceding entries, without any implied aliases.
    let mut result = Codings { replace: false, valid: false, entries: Vec::new() };
    if input.contains(&b'"') || (!accept && input.iter().any(|b| matches!(b, b'=' | b';' | b'*'))) {
        return result;
    }
    result.replace = true;
    let mut entries = HashSet::new();
    result.valid = true;
    for entry in input.split(|&b| b == b',').filter(|e| !e.is_empty()) {
        let entry = trim_lws(entry);
        let mut parts = entry.splitn(2, |&b| b == b';');
        let encoding = trim_lws(parts.next().unwrap_or_default());
        if encoding.iter().copied().any(lws) {
            result.valid = false;
            break;
        }
        if let Some(params) = parts.next() {
            match quality(params) {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    result.valid = false;
                    break;
                }
            }
        }
        entries.insert(encoding.to_ascii_lowercase());
    }
    if result.valid && accept {
        if entries.is_empty() {
            entries.insert(b"*".to_vec());
        } else {
            entries.insert(b"identity".to_vec());
            for (name, alias) in [
                (b"gzip".as_slice(), b"x-gzip".as_slice()),
                (b"compress".as_slice(), b"x-compress".as_slice()),
            ] {
                if entries.contains(name) || entries.contains(alias) {
                    entries.insert(name.to_vec());
                    entries.insert(alias.to_vec());
                }
            }
        }
    }
    result.entries = entries.into_iter().map(|bytes| Coding { bytes }).collect();
    result
}

fn trim_ascii(mut input: &[u8]) -> &[u8] {
    // base::TrimWhitespaceASCII also trims vertical tabs.
    let whitespace = |&b: &u8| b.is_ascii_whitespace() || b == 0x0b;
    while input.first().is_some_and(whitespace) {
        input = &input[1..];
    }
    while input.last().is_some_and(whitespace) {
        input = &input[..input.len() - 1];
    }
    input
}

fn primary(language: &[u8]) -> &[u8] {
    trim_ascii(language.split(|&b| b == b'-').next().unwrap_or_default())
}

fn expand_languages(input: &[u8]) -> Vec<u8> {
    let mut languages = input.split(|&b| b == b',').map(trim_ascii).peekable();
    let mut seen = HashSet::new();
    let mut result = Vec::with_capacity(input.len());
    let mut append = |language| {
        if seen.insert(language) {
            if !result.is_empty() {
                result.push(b',');
            }
            result.extend_from_slice(language);
        }
    };
    while let Some(language) = languages.next() {
        append(language);
        let base = primary(language);
        if !matches!(base, b"x" | b"i") && languages.peek().is_none_or(|next| primary(next) != base)
        {
            append(base);
        }
    }
    result
}

fn language_header(input: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(input.len());
    for (index, language) in input.split(|&b| b == b',').filter(|e| !e.is_empty()).enumerate() {
        if index == 0 {
            result.extend_from_slice(language);
        } else {
            result.push(b',');
            result.extend_from_slice(language.split(|&b| b == 0).next().unwrap_or_default());
            result.extend_from_slice(b";q=0.");
            result.push(b'0' + 10 - index.min(9) as u8);
        }
    }
    result
}

fn validator(major: u16, minor: u16, etag: &[u8], strong: bool) -> Validator {
    let version = (major, minor);
    if version < (1, 0) || (strong && version < (1, 1)) {
        return Validator::None;
    }
    if version >= (1, 1) && !etag.is_empty() {
        let weak = etag
            .iter()
            .position(|&b| b == b'/')
            .is_some_and(|slash| trim_lws(&etag[..slash]).eq_ignore_ascii_case(b"w"));
        if !strong || !weak {
            return Validator::Present;
        }
    }
    Validator::CheckModified
}

fn strong_date_validator(age_us: i64) -> bool {
    age_us >= 60_000_000
}

fn http_date(
    year: i32,
    month: i32,
    weekday: i32,
    day: i32,
    hour: i32,
    minute: i32,
    second: i32,
) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let Some(dow) = DAYS.get(weekday as usize) else { return String::new() };
    let Some(mon) = MONTHS.get((month as usize).wrapping_sub(1)) else { return String::new() };
    format!("{dow}, {day:02} {mon} {year:04} {hour:02}:{minute:02}:{second:02} GMT")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_offsets_skip_bad_lines_and_trim_only_space_and_tab() {
        let input = b"\n\tX: bad\rA B:v\n:\r\nY \t:  \t\r\nZ:\xff:\x0b\0";
        let mut cursor = 0;
        let (name, value) = next_header(input, b"\r\n\0", &mut cursor).unwrap();
        assert_eq!(&input[name], b"Y");
        assert_eq!(value.start, input.iter().rposition(|&b| b == b'\r').unwrap());
        assert!(value.is_empty());
        let (name, value) = next_header(input, b"\r\n\0", &mut cursor).unwrap();
        assert_eq!(&input[name], b"Z");
        assert_eq!(&input[value], b"\xff:\x0b");
        assert_eq!(next_header(input, b"\r\n\0", &mut cursor), None);
        assert_eq!(cursor, END);
        assert_eq!(next_header(b"A:B", b"", &mut 0), Some((0..1, 2..3)));
    }

    #[test]
    fn quoted_values_preserve_offsets_and_empty_fields() {
        let input = b", \t, \"a,\\\"c\\\\\",v,";
        let mut cursor = 0;
        let mut values = Vec::new();
        while let Some(range) = next_value(input, b',', false, &mut cursor) {
            values.push(range);
        }
        assert_eq!(values, [0..0, 3..3, 5..14, 15..16, 17..17]);
        assert_eq!(cursor, END);
        assert_eq!(next_value(b"", b',', false, &mut 0), Some(0..0));
        assert_eq!(next_value(b"", b',', true, &mut 0), None);
        assert_eq!(next_value(b"a,\"b,c", b',', true, &mut 2), Some(2..6));
        assert_eq!(next_value(b"x\\,y", b',', false, &mut 0), Some(0..2));
        assert_eq!(next_value(b"x\"q\"", b'"', true, &mut 0), Some(0..1));
    }

    #[test]
    fn parameters_match_permissive_and_strict_unquoting() {
        for input in [b"=x".as_slice(), b"no-equals", b"a= ", b"a\"b=c"] {
            assert!(!parse_parameter(input, false, false).valid);
        }
        let missing = parse_parameter(b"foo", true, true);
        assert!(missing.valid && !missing.has_value && !missing.quoted);
        let empty = parse_parameter(b"x=\"\"", false, true);
        assert!(empty.valid && empty.quoted && empty.decoded.is_empty());
        let truncated = parse_parameter(b"x=\"a\\b", false, false);
        assert!(truncated.valid && !truncated.quoted);
        assert_eq!(truncated.raw, Bounds { begin: 3, end: 6 });
        assert!(!parse_parameter(b"x=\"a\\b", false, true).valid);
        assert_eq!(decode_quoted(b"\"a\\\"", false).as_deref(), Some(b"a".as_slice()));
        assert!(decode_quoted(b"\"a\\\"", true).is_none());
        assert!(decode_quoted(b"\"a\"b\"", true).is_none());
        let bytes = (0..=255).collect::<Vec<u8>>();
        assert_eq!(decode_quoted(&quote(&bytes), true), Some(bytes));
    }

    #[test]
    fn header_validation_covers_the_entire_byte_alphabet() {
        let separators = b"()<>@,;:\\\"/[]?={}";
        for b in 0u8..=255 {
            let token = (33..127).contains(&b) && !separators.contains(&b);
            assert_eq!(is_token(&[b]), token, "byte {b}");
            assert_eq!(is_parm_name(&[b]), token && !b"*'%".contains(&b));
            assert_eq!(valid_value(&[b]), ![0, 10, 13].contains(&b));
        }
        assert!(!is_token(b""));
        assert!(!is_parm_name(b""));
        assert!(valid_value(b""));
        assert!(!safe_header(b"SEC-test", b""));
        assert!(!safe_header(b"ProXy-", b""));
        assert!(!safe_header(b"X-METHOD-override", b"POST, tRaCe\t"));
        assert!(safe_header(b"X-METHOD-override", b"\"POST,TRACE\", PATCH"));
        assert!(safe_method(b"TRACE"));
        assert!(!safe_method(b"get"));
        assert!(idempotent_method(b"DELETE"));
        assert!(!idempotent_method(b"POST"));
    }

    #[test]
    fn raw_headers_fold_only_values_and_strip_wire_nuls() {
        let raw = assemble(
            b"junkHTTP/1.1 200 O\0K\r\nA: 1\r\n\t2\n  \n3\rbad\n X:v\n z\nB:\0\n \xff\n\n",
        );
        assert_eq!(raw, b"HTTP/1.1 200 OK\0A: 1 2 \03\0bad\0 X:v\0 z\0B: \xff\0\0");
        assert_eq!(assemble(b""), b"\0\0");
        assert_eq!(assemble(b"12345HTTP"), b"12345HTTP\0\0");
        assert_eq!(disassemble(b"one\0\0two\0\0"), b"one\r\ntwo\r\n\r\n");
        assert_eq!(disassemble(b""), b"\r\n");
        assert_eq!(request_line(b"GET", b"/path?q=1"), b"GET /path?q=1 HTTP/1.1\r\n");
    }

    fn codings(input: &[u8], accept: bool) -> (bool, bool, Vec<Vec<u8>>) {
        let result = parse_codings(input, accept);
        let mut entries: Vec<_> = result.entries.into_iter().map(|item| item.bytes).collect();
        entries.sort();
        (result.valid, result.replace, entries)
    }

    #[test]
    fn coding_errors_distinguish_untouched_and_partially_written_sets() {
        assert_eq!(codings(b"gzip,\"b\"", true), (false, false, vec![]));
        assert_eq!(codings(b"br, *", false), (false, false, vec![]));
        assert_eq!(codings(b"GZIP, bad value", true), (false, true, vec![b"gzip".to_vec()]));
        assert_eq!(codings(b"GZIP, foo;q=0.", true), (false, true, vec![b"gzip".to_vec()]));
        assert_eq!(codings(b" ,,", false), (true, true, vec![vec![]]));
        assert_eq!(codings(b"br;q=0.000", true), (true, true, vec![b"*".to_vec()]));
        assert_eq!(codings(b"x-gZip;q=1., gzip; Q=0", true), (true, true,
            vec![b"gzip".to_vec(), b"identity".to_vec(), b"x-gzip".to_vec()]));
        for invalid in [b"q=1.0000".as_slice(), b"q=0.00a", b"q=1.1", b"q=0.", b"q=", b"q=2"] {
            assert_eq!(quality(invalid), None);
        }
        assert_eq!(quality(b" Q\t= 0.001"), Some(true));
    }

    #[test]
    fn language_fallbacks_preserve_first_occurrence_and_case() {
        assert_eq!(expand_languages(b"\x0ben-US,en-GB,fr-CA,en,x-p,i-p,EN-US"),
                   b"en-US,en-GB,en,fr-CA,fr,x-p,i-p,EN-US,EN");
        assert_eq!(expand_languages(b"en-US,,fr,,"), b"en-US,en,,fr");
        assert_eq!(language_header(b",a,b,,c,d,e,f,g,h,i,j,k"),
                   b"a,b;q=0.9,c;q=0.8,d;q=0.7,e;q=0.6,f;q=0.5,g;q=0.4,h;q=0.3,i;q=0.2,j;q=0.1,k;q=0.1");
    }

    #[test]
    fn validator_and_date_boundaries() {
        assert!(matches!(validator(0, 9, b"xyz", false), Validator::None));
        assert!(matches!(validator(1, 0, b"xyz", false), Validator::CheckModified));
        assert!(matches!(validator(1, 0, b"xyz", true), Validator::None));
        assert!(matches!(validator(1, 1, b"\tw /\"x\"", true), Validator::CheckModified));
        assert!(matches!(validator(1, 1, b"/", true), Validator::Present));
        assert!(matches!(validator(2, 0, b"W/\"tag\"", false), Validator::Present));
        assert!(!strong_date_validator(59_999_999));
        assert!(strong_date_validator(60_000_000));
        assert_eq!(http_date(2011, 4, 6, 30, 22, 42, 7), "Sat, 30 Apr 2011 22:42:07 GMT");
    }
}
