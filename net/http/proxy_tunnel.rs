// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

mod proxy_connect_state;

// Keep the response policy shared by HTTP/1, HTTP/2 and QUIC CONNECT.
// Native adapters retain framing checks, IO resources and callbacks.
#[cxx::bridge(namespace = "net::proxy_tunnel")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum ResponseAction {
        Reject,
        Establish,
        Authenticate,
    }

    // The outstanding native operation is also the resume point for an
    // asynchronous completion. Terminal actions never issue another I/O.
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum Http1Step {
        Idle,
        GenerateToken,
        CalculateHeaders,
        SendRequest,
        ReadHeaders,
        ProcessHeaders,
        DrainBody,
        ReuseSocket,
        Disconnect,
        CannotReuse,
        Reject,
        Challenge,
        Established,
    }

    #[derive(Default)]
    struct Http1Input {
        request_ready: bool,
        http_1_or_later: bool,
        status: i32,
        buffered: bool,
        body_complete: bool,
    }

    // A native operation is also the resume point for its completion. Both
    // transports enter ReadHeaders and wait using their native stream API.
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum MultiplexedStep {
        Disconnected,
        GenerateToken,
        CalculateHeaders,
        SendRequest,
        ReadHeaders,
        ProcessHeaders,
        Reject,
        Challenge,
        Open,
        Closed,
    }

    #[derive(Default)]
    struct MultiplexedInput {
        http_1_or_later: bool,
        status: i32,
    }

    extern "Rust" {
        fn multiplexed_next(
            step: MultiplexedStep,
            result: i32,
            input: MultiplexedInput,
        ) -> MultiplexedStep;
        fn http1_restart(
            keep_alive: bool,
            framed: bool,
            connected: bool,
            complete: bool,
        ) -> Http1Step;
        fn http1_next(step: Http1Step, result: i32, input: Http1Input) -> Http1Step;
        fn response_action(status: i32) -> ResponseAction;
        fn keep_challenge_header(name: &[u8]) -> bool;
    }
}

use ffi::{Http1Input, Http1Step, MultiplexedInput, MultiplexedStep, ResponseAction};

// A challenge body with no known end cannot be separated from a new response.
// The idle check is intentionally deferred until after the last body read.
fn http1_restart(keep_alive: bool, framed: bool, connected: bool, complete: bool) -> Http1Step {
    if !keep_alive || !framed || !connected {
        Http1Step::Disconnect
    } else if complete {
        Http1Step::ReuseSocket
    } else {
        Http1Step::DrainBody
    }
}

// Both synchronous and asynchronous native completions enter here. Idle
// propagates the original result. A failed drain requires a new connection.
fn http1_next(step: Http1Step, result: i32, input: Http1Input) -> Http1Step {
    use Http1Step as Step;
    match step {
        Step::DrainBody if result < 0 => Step::CannotReuse,
        _ if result < 0 => Step::Idle,
        Step::GenerateToken | Step::CalculateHeaders | Step::ProcessHeaders if result != 0 => {
            Step::Idle
        }
        Step::GenerateToken if !input.request_ready => Step::CalculateHeaders,
        Step::GenerateToken | Step::CalculateHeaders => Step::SendRequest,
        Step::SendRequest => Step::ReadHeaders,
        Step::ReadHeaders if input.http_1_or_later => Step::ProcessHeaders,
        Step::ReadHeaders => Step::Reject,
        Step::ProcessHeaders => match response_action(input.status) {
            ResponseAction::Establish if !input.buffered => Step::Established,
            ResponseAction::Authenticate => Step::Challenge,
            // Buffered data before CONNECT completes cannot be tunnel data.
            _ => Step::Reject,
        },
        Step::DrainBody if !input.body_complete => Step::DrainBody,
        Step::DrainBody => Step::ReuseSocket,
        _ => Step::Reject,
    }
}

// Native code calls this after a completed operation. Token generation and
// delegate hooks require OK. Stream header I/O can report a byte count.
fn multiplexed_next(
    step: MultiplexedStep,
    result: i32,
    input: MultiplexedInput,
) -> MultiplexedStep {
    use proxy_connect_state::{next_after, Completion, Next};
    use MultiplexedStep as Step;
    let completion = match step {
        Step::GenerateToken => Completion::Token,
        Step::CalculateHeaders => Completion::RequestHeaders,
        Step::SendRequest => Completion::Send,
        Step::ReadHeaders => Completion::Read,
        Step::ProcessHeaders => Completion::ResponseHeaders,
        _ => return Step::Disconnected,
    };
    // Both transports enter ReadHeaders. Their adapters decide whether to
    // invoke the read operation or wait for a stream callback.
    match next_after(completion, result, input.http_1_or_later) {
        Next::CalculateHeaders => Step::CalculateHeaders,
        Next::SendRequest => Step::SendRequest,
        Next::ReadReply => Step::ReadHeaders,
        Next::ProcessHeaders => Step::ProcessHeaders,
        Next::ProcessCode => match response_action(input.status) {
            ResponseAction::Establish => Step::Open,
            ResponseAction::Authenticate => Step::Challenge,
            _ => Step::Reject,
        },
        _ if completion == Completion::Read && result >= 0 => Step::Reject,
        _ => Step::Disconnected,
    }
}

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
    fn multiplexed_connect_completion_boundaries() {
        use MultiplexedStep as Step;
        let cases = [
            (Step::GenerateToken, 0, false, 0, Step::CalculateHeaders),
            (Step::GenerateToken, -1, false, 0, Step::Disconnected),
            (Step::CalculateHeaders, 0, false, 0, Step::SendRequest),
            (Step::CalculateHeaders, 1, false, 0, Step::Disconnected),
            (Step::SendRequest, 12, false, 0, Step::ReadHeaders),
            (Step::SendRequest, -1, false, 0, Step::Disconnected),
            (Step::ReadHeaders, -2, true, 0, Step::Disconnected),
            (Step::ReadHeaders, 0, false, 0, Step::Reject),
            (Step::ReadHeaders, 4, true, 0, Step::ProcessHeaders),
            (Step::ProcessHeaders, 0, true, 200, Step::Open),
            (Step::ProcessHeaders, 0, true, 407, Step::Challenge),
            (Step::ProcessHeaders, 0, true, 204, Step::Reject),
            (Step::ProcessHeaders, 1, true, 200, Step::Disconnected),
            (Step::ProcessHeaders, -2, true, 407, Step::Disconnected),
        ];
        for (step, result, http_1_or_later, status, expected) in cases {
            let input = MultiplexedInput { http_1_or_later, status };
            assert_eq!(multiplexed_next(step, result, input), expected);
        }
    }

    #[test]
    fn challenge_drain_and_connect_boundaries() {
        use Http1Step as Step;
        assert_eq!(http1_restart(true, false, true, true), Step::Disconnect);
        assert_eq!(http1_restart(true, true, true, false), Step::DrainBody);
        assert_eq!(http1_next(Step::DrainBody, -7, Http1Input::default()), Step::CannotReuse);
        let mut input = Http1Input { body_complete: true, ..Default::default() };
        assert_eq!(http1_next(Step::DrainBody, 4, input), Step::ReuseSocket);
        input = Http1Input { status: 407, buffered: true, ..Default::default() };
        assert_eq!(http1_next(Step::ProcessHeaders, 0, input), Step::Challenge);
        input = Http1Input { status: 200, buffered: true, ..Default::default() };
        assert_eq!(http1_next(Step::ProcessHeaders, 0, input), Step::Reject);
    }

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
