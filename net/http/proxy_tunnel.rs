// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Keep the response policy shared by HTTP/1, HTTP/2 and QUIC CONNECT.
// Transports retain their own framing checks, stream state and callbacks.
#[cxx::bridge(namespace = "net::proxy_tunnel")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum ResponseAction {
        Reject,
        Establish,
        Authenticate,
    }

    extern "Rust" {
        fn response_action(status: i32) -> ResponseAction;
        fn keep_challenge_header(name: &[u8]) -> bool;
    }
}

use ffi::ResponseAction;

// Only 200 establishes a tunnel. Never forward another proxy response as
// target content, even a different 2xx or a redirect (crbug.com/137891).
fn response_action(status: i32) -> ResponseAction {
    match status {
        200 => ResponseAction::Establish,
        407 => ResponseAction::Authenticate,
        _ => ResponseAction::Reject,
    }
}

// A 407 needs its proxy challenge and the fields required for connection
// reuse and body framing. Do not retain cookies or origin authentication.
fn keep_challenge_header(name: &[u8]) -> bool {
    const KEEP: &[&[u8]] = &[
        b"connection",
        b"proxy-connection",
        b"keep-alive",
        b"trailer",
        b"transfer-encoding",
        b"upgrade",
        b"content-length",
        b"proxy-authenticate",
    ];
    KEEP.iter().any(|header| name.eq_ignore_ascii_case(header))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_connect_and_proxy_challenges_can_proceed() {
        assert_eq!(response_action(200), ResponseAction::Establish);
        assert_eq!(response_action(407), ResponseAction::Authenticate);
        for code in [-1, 0, 100, 101, 201, 204, 301, 302, 401, 403, 404, 500, 501, 999] {
            assert_eq!(response_action(code), ResponseAction::Reject);
        }
    }

    #[test]
    fn keep_only_exact_ascii_names_for_the_proxy_challenge() {
        for name in [
            "Connection",
            "Proxy-Connection",
            "Keep-Alive",
            "Trailer",
            "Transfer-Encoding",
            "Upgrade",
            "Content-Length",
            "PrOxY-AuThEnTiCaTe",
        ] {
            assert!(keep_challenge_header(name.as_bytes()));
        }
        for name in [
            "",
            "proxy-authenticate-extra",
            " connection",
            "connection ",
            "WWW-Authenticate",
            "Location",
            "Set-Cookie",
            "Proxy-Authorization",
        ] {
            assert!(!keep_challenge_header(name.as_bytes()));
        }
        assert!(!keep_challenge_header(b"connection\0"));
        assert!(!keep_challenge_header(b"connect\xffon"));
    }
}
