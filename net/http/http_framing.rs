// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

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

    extern "Rust" {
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

fn find_header_boundary(buf: &[u8], new_bytes: usize, mut status_start: usize) -> HeaderBoundary {
    if status_start == NOT_FOUND {
        status_start = buf
            .windows(STATUS_PREFIX.len())
            .take(MAX_STATUS_SLOP + 1)
            .position(|bytes| bytes.eq_ignore_ascii_case(STATUS_PREFIX))
            .unwrap_or(NOT_FOUND);
    }

    let header_end = if status_start != NOT_FOUND {
        // A delimiter can overlap at most three bytes of the previous read.
        // Rescan that suffix to keep one-byte reads linear in the header size.
        let lower_bound = buf.len().saturating_sub(new_bytes).saturating_sub(3);
        find_header_end(buf, status_start.max(lower_bound))
    } else if buf.len() >= MAX_STATUS_SLOP + STATUS_PREFIX.len() {
        0 // The entire buffer is a candidate HTTP/0.9 body.
    } else {
        NOT_FOUND
    };

    HeaderBoundary { status_start, header_end }
}

fn find_header_end(buf: &[u8], start: usize) -> usize {
    let mut previous = 0;
    let mut saw_lf = false;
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
