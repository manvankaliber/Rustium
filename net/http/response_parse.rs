// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::ops::Range;

#[cxx::bridge(namespace = "net::response_parse")]
mod ffi {
    enum VersionError {
        None,
        MissingStatusLine,
        MissingVersion,
        MalformedVersion,
        MalformedVersionNumber,
    }

    struct Version {
        major: u16,
        minor: u16,
        error: VersionError,
    }

    enum StatusSource {
        Parsed,
        MissingNumber,
        MissingStatus,
    }

    // Code and text ranges refer to the input of the corresponding entry point.
    struct Status {
        response_code: i32,
        source: StatusSource,
        code_begin: usize,
        code_len: usize,
        text_begin: usize,
        text_len: usize,
    }

    struct StatusLine {
        original_version: Version,
        major: u16,
        minor: u16,
        status: Status,
    }

    struct HeaderOffsets {
        name_begin: usize,
        name_end: usize,
        value_begin: usize,
        value_end: usize,
    }

    struct RawHeaderBlock {
        status_end: usize,
        headers_begin: usize,
        has_headers: bool,
        // Number of NULs to append after copying the original header bytes.
        missing_nuls: usize,
        // All offsets are relative to the header bytes after the status line.
        headers: Vec<HeaderOffsets>,
    }

    extern "Rust" {
        fn is_token_byte(byte: u8) -> bool;
        fn is_non_coalescing(name: &[u8]) -> bool;
        fn parse_version(line: &[u8]) -> Version;
        fn parse_status(status: &[u8]) -> Status;
        fn parse_status_line(line: &[u8], has_headers: bool) -> StatusLine;
        fn parse_raw_headers(input: &[u8]) -> RawHeaderBlock;
    }
}

fn invalid_version(error: ffi::VersionError) -> ffi::Version {
    ffi::Version { major: 0, minor: 0, error }
}

fn parse_version(line: &[u8]) -> ffi::Version {
    if !line.get(..4).is_some_and(|name| name.eq_ignore_ascii_case(b"HTTP")) {
        return invalid_version(ffi::VersionError::MissingStatusLine);
    }
    let Some(version) = line[4..].strip_prefix(b"/") else {
        return invalid_version(ffi::VersionError::MissingVersion);
    };

    // Keep the historical first-digit/first-dot interpretation, even when
    // extra characters occur before the dot or follow the minor digit.
    let Some(dot) = version.iter().position(|&byte| byte == b'.') else {
        return invalid_version(ffi::VersionError::MalformedVersion);
    };
    let Some(&minor) = version.get(dot + 1) else {
        return invalid_version(ffi::VersionError::MalformedVersion);
    };
    let major = version[0];
    if !major.is_ascii_digit() || !minor.is_ascii_digit() {
        return invalid_version(ffi::VersionError::MalformedVersionNumber);
    }
    ffi::Version {
        major: u16::from(major - b'0'),
        minor: u16::from(minor - b'0'),
        error: ffi::VersionError::None,
    }
}

fn default_status(source: ffi::StatusSource) -> ffi::Status {
    ffi::Status {
        response_code: 200,
        source,
        code_begin: 0,
        code_len: 0,
        text_begin: 0,
        text_len: 0,
    }
}

fn parse_status(status: &[u8]) -> ffi::Status {
    parse_status_at(status, 0)
}

fn parse_status_at(input: &[u8], begin: usize) -> ffi::Status {
    // Only spaces are trimmed for status parsing. Tabs remain significant.
    let mut code_begin = begin;
    while input.get(code_begin) == Some(&b' ') {
        code_begin += 1;
    }

    let mut code_end = code_begin;
    let mut response_code = 0i32;
    // Keep the original digits in the status line and clamp the numeric code.
    while let Some(digit @ b'0'..=b'9') = input.get(code_end).copied() {
        response_code = response_code.saturating_mul(10).saturating_add(i32::from(digit - b'0'));
        code_end += 1;
    }
    if code_end == code_begin {
        return default_status(ffi::StatusSource::MissingNumber);
    }

    let text = trim_range(input, code_end..input.len(), |byte| byte == b' ');
    ffi::Status {
        response_code,
        source: ffi::StatusSource::Parsed,
        code_begin,
        code_len: code_end - code_begin,
        text_begin: text.start,
        text_len: text.len(),
    }
}

fn parse_status_line(line: &[u8], has_headers: bool) -> ffi::StatusLine {
    let original_version = parse_version(line);
    let (major, minor) = match (original_version.major, original_version.minor) {
        (0, 9) if !has_headers => (0, 9),
        (2, 0) => (2, 0),
        version if version >= (1, 1) => (1, 1),
        _ => (1, 0),
    };
    let status = match line.iter().position(|&byte| byte == b' ') {
        Some(space) => parse_status_at(line, space + 1),
        None => default_status(ffi::StatusSource::MissingStatus),
    };
    ffi::StatusLine { original_version, major, minor, status }
}

fn parse_raw_headers(input: &[u8]) -> ffi::RawHeaderBlock {
    let status_end = input.iter().position(|&byte| byte == 0).unwrap_or(input.len());
    let headers_begin = status_end + usize::from(status_end < input.len());
    let raw = &input[headers_begin..];
    let has_headers = raw.first().is_some_and(|&byte| byte != 0);

    // The native string will already have a NUL after the normalized status.
    let missing_nuls = match raw {
        [] => 1,
        [0] | [.., 0, 0] => 0,
        [.., 0] => 1,
        _ => 2,
    };

    let mut headers = Vec::new();
    let mut line_begin = 0;
    // Empty and malformed lines are skipped, including empty lines before
    // further header data. The original bytes are preserved by the caller.
    for raw_line in raw.split_inclusive(|&byte| byte == 0) {
        let line = raw_line.strip_suffix(b"\0").unwrap_or(raw_line);
        index_header_line(line, line_begin, &mut headers);
        line_begin += raw_line.len();
    }
    ffi::RawHeaderBlock { status_end, headers_begin, has_headers, missing_nuls, headers }
}

fn trim_range(
    input: &[u8],
    mut range: Range<usize>,
    is_space: impl Fn(u8) -> bool,
) -> Range<usize> {
    while range.start < range.end && is_space(input[range.start]) {
        range.start += 1;
    }
    while range.start < range.end && is_space(input[range.end - 1]) {
        range.end -= 1;
    }
    range
}

fn is_lws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

pub(super) fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn is_non_coalescing(name: &[u8]) -> bool {
    const NON_COALESCING: &[&[u8]] = &[
        b"date",
        b"expires",
        b"last-modified",
        b"location",
        b"retry-after",
        b"set-cookie",
        b"www-authenticate",
        b"proxy-authenticate",
        b"strict-transport-security",
    ];
    NON_COALESCING.iter().any(|header| name.eq_ignore_ascii_case(header))
}

fn index_header_line(line: &[u8], line_begin: usize, headers: &mut Vec<ffi::HeaderOffsets>) {
    let Some(colon) = line.iter().position(|&byte| byte == b':') else {
        return;
    };
    if colon == 0 || is_lws(line[0]) {
        return;
    }
    let name = trim_range(line, 0..colon, is_lws);
    let name_bytes = &line[name.clone()];
    if !name_bytes.iter().copied().all(is_token_byte) {
        return;
    }

    let values = trim_range(line, colon + 1..line.len(), is_lws);
    let mut name_begin = name.start;
    let mut name_end = name.end;
    let mut push_value = |value: Range<usize>| {
        let value = trim_range(line, value, is_lws);
        headers.push(ffi::HeaderOffsets {
            name_begin: line_begin + name_begin,
            name_end: line_begin + name_end,
            value_begin: line_begin + value.start,
            value_end: line_begin + value.end,
        });
        // Subsequent comma-separated values use an empty name at the end of
        // the complete value field to mark them as continuations.
        name_begin = values.end;
        name_end = values.end;
    };

    let mut part_begin = values.start;
    let mut in_quote = false;
    let mut bytes = line[values.clone()].iter().copied().enumerate();
    while let Some((offset, byte)) = bytes.next() {
        match (in_quote, byte) {
            (_, b'"') => in_quote = !in_quote,
            (true, b'\\') => {
                let _ = bytes.next();
            }
            (false, b',') => {
                if part_begin == values.start && is_non_coalescing(name_bytes) {
                    break;
                }
                let part_end = values.start + offset;
                push_value(part_begin..part_end);
                part_begin = part_end + 1;
            }
            _ => {}
        }
    }
    // This also emits empty tokens and preserves an unterminated quoted tail.
    push_value(part_begin..values.end);
}
