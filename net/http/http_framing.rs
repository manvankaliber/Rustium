// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

mod http_auth_flow;
mod http_auth_params;
mod http_fields;
mod http_preferences;
mod http_response_headers_rust;
mod http_stream_state;
mod http_transaction_state;
mod response_cache;
mod response_parse;

#[cxx::bridge(namespace = "net::http_framing")]
mod ffi {
    struct HeaderBoundary {
        status_start: usize,
        header_end: usize,
    }

    enum HeaderEof {
        EmptyResponse,
        ConnectionClosed,
        Truncated,
        PartialHeaders,
        Http09,
    }

    enum BodyLengthSource {
        NoBody,
        RetainLength,
        ReadHeaders,
    }

    enum BodyEof {
        Complete,
        IncompleteChunked,
        LengthMismatch,
    }

    struct BodyReadLimit {
        read_len: usize,
        remaining_body: u64,
        limit_result: bool,
    }

    struct BufferedRead {
        bytes: usize,
        clear_buffer: bool,
        discard_extra: bool,
    }

    struct BodyReadEnd {
        result: i32,
        save_amount: i32,
    }

    struct ChunkFormat {
        header: [u8; 10],
        header_start: usize,
        trailer: [u8; 2],
        encoded_size: usize,
    }

    #[derive(Default)]
    struct Decoded {
        valid: bool,
        bytes: Vec<u8>,
    }

    extern "Rust" {
        fn protocol_label(info: i32) -> &'static str;
        fn protocol_group(info: i32) -> i32;
        fn is_safe_method(method: &[u8]) -> bool;
        fn is_idempotent(method: &[u8]) -> bool;
        fn is_safe_header(name: &[u8], value: &[u8]) -> bool;
        fn valid_value(value: &[u8]) -> bool;
        fn is_token(input: &[u8], parameter: bool) -> bool;
        fn quote(value: &[u8]) -> Vec<u8>;
        fn unquote(value: &[u8], strict: bool) -> Decoded;
        fn status_start(input: &[u8]) -> usize;
        fn find_header_end(buf: &[u8], start: usize, allow_empty: bool) -> usize;
        fn assemble_headers(input: &[u8]) -> Vec<u8>;
        fn wire_headers(input: &[u8]) -> Vec<u8>;
        fn find_header_boundary(
            buf: &[u8],
            new_bytes: usize,
            status_start: usize,
        ) -> HeaderBoundary;
        fn classify_header_eof(
            has_data: bool,
            reused: bool,
            cryptographic: bool,
            found_status: bool,
        ) -> HeaderEof;
        fn starts_with_icy(buf: &[u8]) -> bool;
        fn body_length_source(status: i32, method: &[u8], current_length: i64) -> BodyLengthSource;
        fn is_body_complete(chunked: bool, chunk_eof: bool, length: i64, read: i64) -> bool;
        fn can_find_end(chunked: bool, length: i64) -> bool;
        fn classify_body_eof(complete: bool, chunked: bool, length: i64) -> BodyEof;
        fn body_read_limit(
            truncate: bool,
            chunked: bool,
            length: i64,
            read: i64,
            requested: usize,
        ) -> BodyReadLimit;
        fn plan_buffered_read(
            limit: BodyReadLimit,
            truncate: bool,
            available: usize,
        ) -> BufferedRead;
        fn limit_body_read_result(
            truncate: bool,
            chunked: bool,
            length: i64,
            read: i64,
            requested: usize,
            result: i32,
        ) -> i32;
        fn finish_body_read(
            result: i32,
            length: i64,
            read: i64,
            chunked: bool,
            bytes_after_eof: i32,
        ) -> BodyReadEnd;
        fn can_consider_reuse(chunked: bool, length: i64, keep_alive: bool) -> bool;
        fn can_reuse_after_body(buffered_after_body: bool, discarded_extra: bool) -> bool;
        fn format_chunk(payload_len: usize, output_len: usize) -> ChunkFormat;
    }
}

use ffi::{
    BodyEof, BodyLengthSource, BodyReadEnd, BodyReadLimit, BufferedRead, ChunkFormat,
    HeaderBoundary, HeaderEof,
};

// Matches std::string::npos on the native side.
const NOT_FOUND: usize = usize::MAX;
const STATUS_PREFIX: &[u8] = b"http";
const MAX_STATUS_SLOP: usize = 4;

// Indexed by the persisted HttpConnectionInfo values. The retired SPDY/2
// slot has a histogram group but is invalid for ALPN protocol reporting.
const PROTOCOL_LABELS: [&str; 43] = [
    "unknown",         // 0
    "http/1.1",        // 1
    "",                // 2
    "spdy/3",          // 3
    "h2",              // 4
    "http/2+quic",     // 5
    "h2",              // 6
    "h2",              // 7
    "http/0.9",        // 8
    "http/1.0",        // 9
    "http/2+quic/32",  // 10
    "http/2+quic/33",  // 11
    "http/2+quic/34",  // 12
    "http/2+quic/35",  // 13
    "http/2+quic/36",  // 14
    "http/2+quic/37",  // 15
    "http/2+quic/38",  // 16
    "http/2+quic/39",  // 17
    "http/2+quic/40",  // 18
    "http/2+quic/41",  // 19
    "http/2+quic/42",  // 20
    "http/2+quic/43",  // 21
    "h3-Q099",         // 22
    "http/2+quic/44",  // 23
    "http/2+quic/45",  // 24
    "http/2+quic/46",  // 25
    "http/2+quic/47",  // 26
    "http2+quic/999",  // 27
    "h3-Q048",         // 28
    "h3-Q049",         // 29
    "h3-Q050",         // 30
    "h3-T048",         // 31
    "h3-T049",         // 32
    "h3-T050",         // 33
    "h3-T099",         // 34
    "h3-25",           // 35
    "h3-27",           // 36
    "h3-28",           // 37
    "h3-29",           // 38
    "h3-T051",         // 39
    "h3",              // 40
    "h3/quic2draft01", // 41
    "h3/quic2draft08", // 42
];

fn protocol_label(info: i32) -> &'static str {
    PROTOCOL_LABELS.get(info as usize).copied().unwrap_or("")
}

fn protocol_group(info: i32) -> i32 {
    // HttpConnectionInfoCoarse values, also used in persisted metrics.
    match info {
        1 | 8 | 9 => 0,     // HTTP/1.x and HTTP/0.9
        2..=4 | 6 | 7 => 1, // HTTP/2 including SPDY and draft versions
        5 | 10..=42 => 2,   // QUIC
        0 => 3,             // Other
        _ => -1,
    }
}

fn is_safe_method(method: &[u8]) -> bool {
    matches!(method, b"GET" | b"HEAD" | b"OPTIONS" | b"TRACE")
}

fn is_idempotent(method: &[u8]) -> bool {
    is_safe_method(method) || matches!(method, b"PUT" | b"DELETE")
}

fn lws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn trim_lws(mut value: &[u8]) -> &[u8] {
    while value.first().is_some_and(|&b| lws(b)) {
        value = &value[1..];
    }
    while value.last().is_some_and(|&b| lws(b)) {
        value = &value[..value.len() - 1];
    }
    value
}

// Split only on unquoted commas. Backslashes escape a single byte inside
// quotes, and the quotes themselves stay in the token.
fn header_values(value: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut quoted = false;
    let mut escaped = false;
    value
        .split(move |&byte| {
            match byte {
                _ if escaped => escaped = false,
                b'\\' if quoted => escaped = true,
                b'"' => quoted = !quoted,
                b',' if !quoted => return true,
                _ => {}
            }
            false
        })
        .map(trim_lws)
        .filter(|token| !token.is_empty())
}

fn forbidden_method(value: &[u8]) -> bool {
    value.eq_ignore_ascii_case(b"connect")
        || value.eq_ignore_ascii_case(b"trace")
        || value.eq_ignore_ascii_case(b"track")
}

fn is_safe_header(name: &[u8], value: &[u8]) -> bool {
    // Fetch's forbidden request headers, including the historical user-agent
    // restriction (crbug.com/571722).
    const BLOCKED: &[&[u8]] = &[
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
    ];
    if name.get(..6).is_some_and(|s| s.eq_ignore_ascii_case(b"proxy-"))
        || name.get(..4).is_some_and(|s| s.eq_ignore_ascii_case(b"sec-"))
        || BLOCKED.iter().any(|field| field.eq_ignore_ascii_case(name))
    {
        return false;
    }
    if !name.eq_ignore_ascii_case(b"x-http-method")
        && !name.eq_ignore_ascii_case(b"x-http-method-override")
        && !name.eq_ignore_ascii_case(b"x-method-override")
    {
        return true;
    }

    !header_values(value).any(forbidden_method)
}

fn valid_value(value: &[u8]) -> bool {
    !value.iter().any(|&b| matches!(b, 0 | b'\r' | b'\n'))
}

fn is_token(input: &[u8], parameter: bool) -> bool {
    !input.is_empty()
        && input.iter().all(|&b| {
            response_parse::is_token_byte(b) && !(parameter && matches!(b, b'*' | b'\'' | b'%'))
        })
}

fn quote(value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() + 2);
    out.push(b'"');
    for &byte in value {
        if matches!(byte, b'\\' | b'"') {
            out.push(b'\\');
        }
        out.push(byte);
    }
    out.push(b'"');
    out
}

fn unquote(value: &[u8], strict: bool) -> ffi::Decoded {
    let [b'"', inner @ .., b'"'] = value else { return Default::default() };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut escaped = false;
    for &byte in inner {
        if !escaped && byte == b'\\' {
            escaped = true;
            continue;
        }
        if strict && !escaped && byte == b'"' {
            return Default::default();
        }
        bytes.push(byte);
        escaped = false;
    }
    if strict && escaped {
        return Default::default();
    }
    ffi::Decoded { valid: true, bytes }
}

fn status_start(input: &[u8]) -> usize {
    input
        .windows(STATUS_PREFIX.len())
        .take(MAX_STATUS_SLOP + 1)
        .position(|bytes| bytes.eq_ignore_ascii_case(STATUS_PREFIX))
        .unwrap_or(NOT_FOUND)
}

fn assemble_headers(input: &[u8]) -> Vec<u8> {
    let input = input.get(status_start(input)..).unwrap_or(input);
    let mut lines = input.split(|&b| matches!(b, b'\r' | b'\n'));
    let mut raw = Vec::with_capacity(input.len() + 2);
    raw.extend_from_slice(lines.next().unwrap_or_default());
    let mut continuable = false;
    for line in lines.filter(|line| !line.is_empty()) {
        if continuable && lws(line[0]) {
            raw.push(b' ');
            let start = line.iter().position(|&b| !lws(b)).unwrap_or(line.len());
            raw.extend_from_slice(&line[start..]);
        } else {
            // A continuation can only follow a nonempty header name.
            continuable = !lws(line[0]) && line[0] != b':' && line.contains(&b':');
            raw.push(b'\n');
            raw.extend_from_slice(line);
        }
    }
    raw.extend_from_slice(b"\n\n");
    // Discard input NULs before converting the real line separators.
    raw.retain(|&b| b != 0);
    for byte in &mut raw {
        if *byte == b'\n' {
            *byte = 0;
        }
    }
    raw
}

fn wire_headers(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() + 2);
    for line in input.split(|&b| b == 0).filter(|line| !line.is_empty()) {
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out
}

fn find_header_boundary(buf: &[u8], new_bytes: usize, mut status_start: usize) -> HeaderBoundary {
    if status_start == NOT_FOUND {
        status_start = self::status_start(buf);
    }

    let header_end = if status_start != NOT_FOUND {
        // A delimiter can overlap at most three bytes of the previous read.
        // Rescan that suffix to keep one-byte reads linear in the header size.
        let lower_bound = buf.len().saturating_sub(new_bytes).saturating_sub(3);
        find_header_end(buf, status_start.max(lower_bound), false)
    } else if buf.len() >= MAX_STATUS_SLOP + STATUS_PREFIX.len() {
        0 // The entire buffer is a candidate HTTP/0.9 body.
    } else {
        NOT_FOUND
    };

    HeaderBoundary { status_start, header_end }
}

fn find_header_end(buf: &[u8], start: usize, allow_empty: bool) -> usize {
    let mut previous = if allow_empty { b'\n' } else { 0 };
    let mut saw_lf = allow_empty;
    for (offset, &byte) in buf.iter().enumerate().skip(start) {
        match byte {
            b'\n' if saw_lf => return offset + 1,
            b'\n' => saw_lf = true,
            b'\r' if previous == b'\n' => {}
            _ => saw_lf = false,
        }
        previous = byte;
    }
    NOT_FOUND
}

fn classify_header_eof(
    has_data: bool,
    reused: bool,
    cryptographic: bool,
    found_status: bool,
) -> HeaderEof {
    if !has_data {
        // On a reused connection, the peer may have closed before our request.
        if reused {
            HeaderEof::ConnectionClosed
        } else {
            HeaderEof::EmptyResponse
        }
    } else if cryptographic {
        // Even a short HTTP/0.9-looking response could be a truncated status line.
        HeaderEof::Truncated
    } else if found_status {
        HeaderEof::PartialHeaders
    } else {
        HeaderEof::Http09
    }
}

fn starts_with_icy(buf: &[u8]) -> bool {
    buf.get(..3).is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"icy"))
}

fn body_length_source(status: i32, method: &[u8], current_length: i64) -> BodyLengthSource {
    if status / 100 == 1 || matches!(status, 204 | 205 | 304) || method == b"HEAD" {
        BodyLengthSource::NoBody
    } else if current_length == -1 {
        // The native caller checks Transfer-Encoding before reading Content-Length.
        BodyLengthSource::ReadHeaders
    } else {
        BodyLengthSource::RetainLength
    }
}

fn is_body_complete(chunked: bool, chunk_eof: bool, length: i64, read: i64) -> bool {
    if chunked {
        chunk_eof
    } else {
        length != -1 && read >= length
    }
}

fn can_find_end(chunked: bool, length: i64) -> bool {
    chunked || length >= 0
}

fn classify_body_eof(complete: bool, chunked: bool, length: i64) -> BodyEof {
    // EOF is also the normal terminator for a close-delimited response.
    if complete || !can_find_end(chunked, length) {
        BodyEof::Complete
    } else if chunked {
        BodyEof::IncompleteChunked
    } else {
        BodyEof::LengthMismatch
    }
}

fn body_read_limit(
    truncate: bool,
    chunked: bool,
    length: i64,
    read: i64,
    requested: usize,
) -> BodyReadLimit {
    let limit_result = truncate && !chunked && length >= 0;
    if !limit_result {
        return BodyReadLimit { read_len: requested, remaining_body: 0, limit_result };
    }

    let remaining_body = u64::try_from(length - read).expect("body read exceeds Content-Length");
    let read_len = requested.min(usize::try_from(remaining_body).unwrap_or(usize::MAX));
    BodyReadLimit { read_len, remaining_body, limit_result }
}

fn plan_buffered_read(limit: BodyReadLimit, truncate: bool, available: usize) -> BufferedRead {
    let bytes = available.min(limit.read_len);
    // Keep the zero-byte read behavior even when there is no fixed length.
    let discard_extra = truncate && bytes as u64 == limit.remaining_body && available > bytes;
    BufferedRead { bytes, clear_buffer: discard_extra || bytes == available, discard_extra }
}

fn limit_body_read_result(
    truncate: bool,
    chunked: bool,
    length: i64,
    read: i64,
    requested: usize,
    result: i32,
) -> i32 {
    let limit = body_read_limit(truncate, chunked, length, read, requested);
    if limit.limit_result && result > 0 && result as usize > limit.read_len {
        // read_len is smaller than the positive i32 result.
        limit.read_len as i32
    } else {
        result
    }
}

fn finish_body_read(
    result: i32,
    length: i64,
    read: i64,
    chunked: bool,
    bytes_after_eof: i32,
) -> BodyReadEnd {
    if chunked {
        return BodyReadEnd { result, save_amount: bytes_after_eof };
    }
    if length >= 0 && read > length {
        let save_amount = (read - length) as i32;
        let result = if result > 0 { result - save_amount } else { result };
        return BodyReadEnd { result, save_amount };
    }
    BodyReadEnd { result, save_amount: 0 }
}

fn can_consider_reuse(chunked: bool, length: i64, keep_alive: bool) -> bool {
    can_find_end(chunked, length) && keep_alive
}

fn can_reuse_after_body(buffered_after_body: bool, discarded_extra: bool) -> bool {
    !buffered_after_body && !discarded_extra
}

fn format_chunk(payload_len: usize, output_len: usize) -> ChunkFormat {
    const CRLF: [u8; 2] = *b"\r\n";
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut chunk =
        ChunkFormat { header: [0; 10], header_start: 0, trailer: CRLF, encoded_size: 0 };

    // The caller reserves space for eight hex digits and two CRLFs, even
    // when the length can be formatted with fewer digits.
    let overhead = chunk.header.len() + chunk.trailer.len();
    if output_len.saturating_sub(payload_len) < overhead {
        return chunk;
    }

    let mut start = chunk.header.len() - CRLF.len();
    chunk.header[start..].copy_from_slice(&CRLF);
    // Preserve the native 32-bit conversion used by the previous %X formatter.
    let mut size = payload_len as u32;
    loop {
        start -= 1;
        chunk.header[start] = HEX[(size & 0xF) as usize];
        size >>= 4;
        if size == 0 {
            break;
        }
    }
    chunk.header_start = start;
    chunk.encoded_size = payload_len + overhead - start;
    chunk
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn additional_headers_start_after_an_implied_line_break() {
        for (input, end) in [(b"\n".as_slice(), 1), (b"\r\n", 2), (b"A:x\n\n", 5)] {
            assert_eq!(find_header_end(input, 0, true), end);
        }
        assert_eq!(find_header_end(b"\r\n", 0, false), NOT_FOUND);
        assert_eq!(find_header_end(b"\r\r\n", 0, true), NOT_FOUND);
        assert_eq!(find_header_end(b"prefix\r\n", 6, true), 8);
        assert_eq!(find_header_end(b"\n\r\n", usize::MAX, true), NOT_FOUND);
        assert_eq!(status_start(b"\0a\0bhttp"), 4);
        assert_eq!(status_start(b"\0a\0b\0http"), NOT_FOUND);
    }

    #[test]
    fn scans_split_header_boundary_with_status_slop() {
        let first = b"\xff\0zzHtTp/1.1 200 OK\r\nX: \xff\r";
        let boundary = find_header_boundary(first, first.len(), NOT_FOUND);
        assert_eq!(boundary.status_start, 4);
        assert_eq!(boundary.header_end, NOT_FOUND);

        let mut next = first.to_vec();
        next.extend_from_slice(b"\n\r\n\0body");
        let boundary = find_header_boundary(&next, 8, boundary.status_start);
        assert_eq!(boundary.header_end, first.len() + 3);
        assert_eq!(&next[boundary.header_end..], b"\0body");
    }

    #[test]
    fn formats_chunk_with_the_full_required_reservation() {
        assert_eq!(format_chunk(15, 26).encoded_size, 0);

        let chunk = format_chunk(15, 27);
        assert_eq!(&chunk.header[chunk.header_start..], b"F\r\n");
        assert_eq!(chunk.trailer, *b"\r\n");
        assert_eq!(chunk.encoded_size, 20);

        let end = format_chunk(0, 12);
        assert_eq!(&end.header[end.header_start..], b"0\r\n");
        assert_eq!(end.encoded_size, 5);
    }
}
