// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::BTreeMap;

#[cxx::bridge(namespace = "net::server_request")]
mod ffi {
    enum RequestAction {
        IncompleteHeaders,
        InvalidHeaders,
        UnsupportedProtocol,
        Upgrade,
        InvalidContentLength,
        IncompleteBody,
        HttpRequest,
    }

    struct ByteRange {
        present: bool,
        start: usize,
        length: usize,
    }

    struct RequestHeader {
        name: Vec<u8>,
        value: Vec<u8>,
    }

    struct ParsedRequest {
        action: RequestAction,
        // Header end on success, error offset on failure, or zero when partial.
        position: usize,
        body_length: usize,
        method: ByteRange,
        path: ByteRange,
        protocol: ByteRange,
        headers: Vec<RequestHeader>,
    }

    struct ResponseHeader<'a> {
        name: &'a [u8],
        value: &'a [u8],
    }

    extern "Rust" {
        fn parse_headers(data: &[u8], position: usize) -> ParsedRequest;
        fn parse_request(data: &[u8]) -> ParsedRequest;
        fn has_header_value(value: &[u8], member: &[u8]) -> bool;
        fn join_header_values(first: &[u8], second: &[u8]) -> Vec<u8>;
        fn format_content_length(length: usize) -> Vec<u8>;
        fn serialize_response(
            status: i32,
            reason: &[u8],
            headers: &[ResponseHeader<'_>],
            body: &[u8],
        ) -> Vec<u8>;
    }
}

use ffi::{ByteRange, ParsedRequest, RequestAction, RequestHeader, ResponseHeader};

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Method,
    Url,
    Protocol,
    Header,
    Name,
    Separator,
    Value,
    Done,
    Error,
}

use State::{Done, Error, Header, Method, Name, Protocol, Separator, Url, Value};

// Preserve the original server parser's transitions, including its legacy
// handling of lone LF bytes and name tokens followed by CRLF.
const TRANSITIONS: [[State; 5]; 9] = [
    // Space or tab, CR, LF, colon, other.
    [Url, Error, Error, Error, Method],
    [Protocol, Error, Error, Url, Url],
    [Error, Header, Name, Error, Protocol],
    [Error, Error, Name, Error, Error],
    [Separator, Done, Error, Value, Name],
    [Separator, Error, Error, Value, Error],
    [Value, Header, Name, Value, Value],
    [Error, Error, Done, Error, Error],
    [Error, Error, Error, Error, Error],
];

fn input_column(byte: u8) -> usize {
    match byte {
        b' ' | b'\t' => 0,
        b'\r' => 1,
        b'\n' => 2,
        b':' => 3,
        _ => 4,
    }
}

impl ByteRange {
    const ABSENT: Self = Self { present: false, start: 0, length: 0 };

    fn token(start: usize, end: usize) -> Self {
        Self { present: true, start, length: end - start }
    }
}

fn append_header_value(value: &mut Vec<u8>, next: &[u8]) {
    value.reserve(1 + next.len());
    value.push(b',');
    value.extend_from_slice(next);
}

fn join_header_values(first: &[u8], second: &[u8]) -> Vec<u8> {
    let mut joined = Vec::with_capacity(first.len() + 1 + second.len());
    joined.extend_from_slice(first);
    append_header_value(&mut joined, second);
    joined
}

type Headers = BTreeMap<Vec<u8>, Vec<u8>>;

fn parse_head(data: &[u8], start_pos: usize, headers: &mut Headers) -> ParsedRequest {
    let mut result = ParsedRequest {
        action: RequestAction::IncompleteHeaders,
        position: 0,
        body_length: 0,
        method: ByteRange::ABSENT,
        path: ByteRange::ABSENT,
        protocol: ByteRange::ABSENT,
        headers: Vec::new(),
    };
    let mut state = Method;
    let mut token_start = start_pos;
    let mut header_name = Vec::new();
    for (pos, &byte) in data.iter().enumerate().skip(start_pos) {
        let next = TRANSITIONS[state as usize][input_column(byte)];
        if byte == 0 || next == Error {
            result.action = RequestAction::InvalidHeaders;
            result.position = pos;
            break;
        }
        if state == Done {
            result.action = RequestAction::HttpRequest;
            result.position = pos + 1;
            break;
        }
        if next == state {
            continue;
        }

        let token = &data[token_start..pos];
        match state {
            Method => result.method = ByteRange::token(token_start, pos),
            Url => result.path = ByteRange::token(token_start, pos),
            Protocol if token != b"HTTP/1.1" => {
                result.action = RequestAction::UnsupportedProtocol;
                result.position = pos;
                result.protocol = ByteRange::token(token_start, pos);
                break;
            }
            Name => header_name = token.to_ascii_lowercase(),
            Value => {
                // Chromium's ASCII whitespace also includes vertical tab.
                let value_start = token
                    .iter()
                    .position(|&byte| !matches!(byte, b' ' | b'\t'..=b'\r'))
                    .unwrap_or(token.len());
                let value = &token[value_start..];
                match headers.entry(std::mem::take(&mut header_name)) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(value.to_vec());
                    }
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        append_header_value(entry.get_mut(), value);
                    }
                }
            }
            _ => {}
        }
        token_start = pos + 1;
        state = next;
    }
    result
}

fn export_headers(headers: Headers) -> Vec<RequestHeader> {
    headers.into_iter().map(|(name, value)| RequestHeader { name, value }).collect()
}

fn parse_headers(data: &[u8], position: usize) -> ParsedRequest {
    let mut headers = Headers::new();
    let mut result = parse_head(data, position, &mut headers);
    result.headers = export_headers(headers);
    result
}

fn has_header_value(value: &[u8], member: &[u8]) -> bool {
    value.split(|&byte| byte == b',').filter(|item| !item.is_empty()).any(|item| {
        let non_whitespace = |&byte: &u8| !matches!(byte, b' ' | b'\t');
        let start = item.iter().position(non_whitespace).unwrap_or(item.len());
        let item = &item[start..];
        let end = item.iter().rposition(non_whitespace).map_or(0, |last| last + 1);
        let item = &item[..end];
        item.len() == member.len()
            && item
                .iter()
                .zip(member)
                .all(|(&byte, &expected)| byte.to_ascii_lowercase() == expected)
    })
}

fn parse_content_length(value: &[u8]) -> Option<usize> {
    let digits = value.strip_prefix(b"+").unwrap_or(value);
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0usize, |length, &byte| {
        if !byte.is_ascii_digit() {
            return None;
        }
        length.checked_mul(10)?.checked_add(usize::from(byte - b'0'))
    })
}

fn parse_request(data: &[u8]) -> ParsedRequest {
    let mut headers = Headers::new();
    let mut result = parse_head(data, 0, &mut headers);
    if result.action != RequestAction::HttpRequest {
        return result;
    }

    let contains = |name: &[u8], member: &[u8]| {
        headers.get(name).is_some_and(|value| has_header_value(value, member))
    };
    if contains(b"connection", b"upgrade") && contains(b"upgrade", b"websocket") {
        result.action = RequestAction::Upgrade;
    } else if let Some(value) = headers.get(b"content-length".as_slice()) {
        const MAX_BODY_SIZE: usize = 100 << 20;
        match parse_content_length(value) {
            Some(length) if length <= MAX_BODY_SIZE => {
                result.body_length = length;
                if data.len() - result.position < length {
                    result.action = RequestAction::IncompleteBody;
                }
            }
            _ => result.action = RequestAction::InvalidContentLength,
        }
    }
    result.headers = export_headers(headers);
    result
}

fn format_content_length(length: usize) -> Vec<u8> {
    length.to_string().into_bytes()
}

fn serialize_response(
    status: i32,
    reason: &[u8],
    headers: &[ResponseHeader<'_>],
    body: &[u8],
) -> Vec<u8> {
    let mut response = Vec::from(b"HTTP/1.1 ".as_slice());
    response.extend_from_slice(status.to_string().as_bytes());
    response.push(b' ');
    response.extend_from_slice(reason);
    response.extend_from_slice(b"\r\n");
    for header in headers {
        response.extend_from_slice(header.name);
        response.push(b':');
        response.extend_from_slice(header.value);
        response.extend_from_slice(b"\r\n");
    }
    response.extend_from_slice(b"\r\n");
    response.extend_from_slice(body);
    response
}
