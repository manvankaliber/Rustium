// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Completion policy for the shared HTTP/2 and HTTP/3 CONNECT handshake.
//! Native transports own asynchronous operations, callbacks, response storage,
//! and NetLog. The decision is made only after an operation has completed.

#[cxx::bridge(namespace = "net::proxy_connect_state")]
mod ffi {
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum Completion {
        Token,
        RequestHeaders,
        Send,
        Read,
        ResponseHeaders,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum Next {
        None,
        CalculateHeaders,
        SendRequest,
        ReadReply,
        WaitReply,
        ProcessHeaders,
        ProcessCode,
    }
    struct Transition {
        next: Next,
        result: i32,
        merge_headers: bool,
        begin_read_log: bool,
        log_response: bool,
    }
    extern "Rust" {
        fn request_line(host_and_port: &[u8]) -> Vec<u8>;
        fn complete(
            stage: Completion,
            result: i32,
            quic: bool,
            http_1_or_later: bool,
            io_pending: i32,
            tunnel_failed: i32,
        ) -> Transition;
    }
}
pub(super) use ffi::{Completion, Next};
use ffi::Transition;

fn request_line(host_and_port: &[u8]) -> Vec<u8> {
    // The native formatter consumed c_str(), so a NUL ends the authority.
    let authority = host_and_port.split(|&byte| byte == 0).next().unwrap_or_default();
    [b"CONNECT ".as_slice(), authority, b" HTTP/1.1\r\n"].concat()
}

fn complete(
    stage: Completion,
    result: i32,
    quic: bool,
    http_1_or_later: bool,
    io_pending: i32,
    tunnel_failed: i32,
) -> Transition {
    let next = match next_after(stage, result, http_1_or_later) {
        Next::ReadReply if !quic => Next::WaitReply,
        next => next,
    };
    let completion_result = match next {
        Next::ReadReply | Next::ProcessHeaders => 0,
        Next::WaitReply => io_pending,
        _ if stage == Completion::Read && result >= 0 => tunnel_failed,
        _ => result,
    };
    Transition {
        next,
        result: completion_result,
        merge_headers: next == Next::SendRequest,
        begin_read_log: stage == Completion::Send && (result >= 0 || result == io_pending),
        log_response: next == Next::ProcessHeaders,
    }
}

pub(super) fn next_after(stage: Completion, result: i32, http_1_or_later: bool) -> Next {
    match stage {
        Completion::Token if result == 0 => Next::CalculateHeaders,
        Completion::RequestHeaders if result == 0 => Next::SendRequest,
        Completion::Send if result >= 0 => Next::ReadReply,
        Completion::Read if result >= 0 && http_1_or_later => Next::ProcessHeaders,
        Completion::ResponseHeaders if result == 0 => Next::ProcessCode,
        _ => Next::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const PENDING: i32 = -1;
    const FAILED: i32 = -111;
    fn step(stage: Completion, result: i32, quic: bool, version: bool) -> Transition {
        complete(stage, result, quic, version, PENDING, FAILED)
    }
    #[test]
    fn request_line_preserves_authority_bytes_and_c_string_boundary() {
        assert_eq!(request_line(b"example.test:443"), b"CONNECT example.test:443 HTTP/1.1\r\n");
        assert_eq!(request_line(b"[::1]:443"), b"CONNECT [::1]:443 HTTP/1.1\r\n");
        assert_eq!(request_line(b"a\0b"), b"CONNECT a HTTP/1.1\r\n");
        assert_eq!(request_line(b""), b"CONNECT  HTTP/1.1\r\n");
    }
    #[test]
    fn synchronous_and_async_completion_follow_transport_order() {
        for quic in [false, true] {
            let t = step(Completion::Token, 0, quic, true);
            assert_eq!(t.next, Next::CalculateHeaders);
            let t = step(Completion::RequestHeaders, 0, quic, true);
            assert_eq!(t.next, Next::SendRequest);
            assert!(t.merge_headers);
            for result in [0, 7] {
                let t = step(Completion::Send, result, quic, true);
                assert!(t.begin_read_log);
                assert_eq!(t.next, if quic { Next::ReadReply } else { Next::WaitReply });
                assert_eq!(t.result, if quic { 0 } else { PENDING });
            }
            let t = step(Completion::Read, 42, quic, true);
            assert_eq!(t.next, Next::ProcessHeaders);
            assert_eq!(t.result, 0);
            assert!(t.log_response);
            assert_eq!(step(Completion::ResponseHeaders, 0, quic, true).next, Next::ProcessCode);
        }
    }
    #[test]
    fn failed_operations_keep_original_error_and_do_not_advance() {
        for quic in [false, true] {
            for stage in [
                Completion::Token,
                Completion::RequestHeaders,
                Completion::Send,
                Completion::Read,
                Completion::ResponseHeaders,
            ] {
                let t = step(stage, -42, quic, false);
                assert_eq!(t.next, Next::None);
                assert_eq!(t.result, -42);
                assert!(!t.begin_read_log && !t.log_response && !t.merge_headers);
            }
            let t = step(Completion::Read, 0, quic, false);
            assert_eq!(t.next, Next::None);
            assert_eq!(t.result, FAILED);
            assert!(!t.log_response);
            let t = step(Completion::Send, PENDING, quic, false);
            assert!(t.begin_read_log);
            assert_eq!(t.next, Next::None);
        }
    }
    #[test]
    fn positive_token_and_delegate_results_do_not_advance() {
        for stage in [Completion::Token, Completion::RequestHeaders, Completion::ResponseHeaders] {
            let t = step(stage, 5, true, true);
            assert_eq!(t.next, Next::None);
            assert_eq!(t.result, 5);
            assert!(!t.merge_headers);
        }
    }
}
