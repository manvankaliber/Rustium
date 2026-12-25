// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::websocket_connection")]
mod ffi {
    struct ResponseDecision {
        upgrade: bool,
        report_response_code: bool,
        failure_message: &'static str,
    }

    struct UpgradeResult {
        net_error: i32,
        message: &'static str,
    }

    struct FailureMessage {
        text: &'static str,
        append_net_error: bool,
    }

    enum AuthAction {
        Wait,
        Fail,
        Complete,
    }

    enum Http2ReadAction {
        ReadBuffered,
        ReturnError,
        Wait,
    }

    extern "Rust" {
        fn classify_response(extended_connect: bool, code: i32) -> ResponseDecision;
        fn check_upgrade(has_stream: bool, readable: bool) -> UpgradeResult;
        fn fallback_failure_message(net_error: i32) -> FailureMessage;
        fn classify_auth_result(net_error: i32) -> AuthAction;

        fn http2_read_action(
            has_buffered_data: bool,
            has_stream: bool,
            end_stream_received: bool,
        ) -> Http2ReadAction;
        fn http2_can_write(has_stream: bool, end_stream_sent: bool) -> bool;
        fn http2_close_error(status: i32) -> i32;
    }
}

use ffi::{AuthAction, FailureMessage, Http2ReadAction, ResponseDecision, UpgradeResult};

// Mirrored by the static assertions in websocket_stream.cc.
const OK: i32 = 0;
const ERR_IO_PENDING: i32 = -1;
const ERR_FAILED: i32 = -2;
const ERR_ABORTED: i32 = -3;
const ERR_TIMED_OUT: i32 = -7;
const ERR_CONNECTION_CLOSED: i32 = -100;
const ERR_TUNNEL_CONNECTION_FAILED: i32 = -111;

const HTTP_SWITCHING_PROTOCOLS: i32 = 101;
const HTTP_OK: i32 = 200;
const HTTP_UNAUTHORIZED: i32 = 401;
const HTTP_PROXY_AUTHENTICATION_REQUIRED: i32 = 407;

fn classify_response(extended_connect: bool, code: i32) -> ResponseDecision {
    if extended_connect {
        return ResponseDecision {
            upgrade: code == HTTP_OK,
            report_response_code: false,
            failure_message: "",
        };
    }

    ResponseDecision {
        upgrade: code == HTTP_SWITCHING_PROTOCOLS,
        report_response_code: true,
        failure_message: match code {
            HTTP_UNAUTHORIZED => "HTTP Authentication failed; no valid credentials available",
            HTTP_PROXY_AUTHENTICATION_REQUIRED => "Proxy authentication failed",
            _ => "",
        },
    }
}

fn check_upgrade(has_stream: bool, readable: bool) -> UpgradeResult {
    let (net_error, message) = if !has_stream {
        (
            ERR_FAILED,
            "No handshake stream has been created or handshake stream is already destroyed.",
        )
    } else if !readable {
        (ERR_CONNECTION_CLOSED, "Handshake stream is not readable.")
    } else {
        (OK, "")
    };
    UpgradeResult { net_error, message }
}

fn fallback_failure_message(net_error: i32) -> FailureMessage {
    let (text, append_net_error) = match net_error {
        OK | ERR_IO_PENDING => ("", false),
        ERR_ABORTED => ("WebSocket opening handshake was canceled", false),
        ERR_TIMED_OUT => ("WebSocket opening handshake timed out", false),
        // There is no proxy endpoint in the response info for this error.
        ERR_TUNNEL_CONNECTION_FAILED => ("Establishing a tunnel via proxy server failed.", false),
        _ => ("Error in connection establishment: ", true),
    };
    FailureMessage { text, append_net_error }
}

fn classify_auth_result(net_error: i32) -> AuthAction {
    match net_error {
        ERR_IO_PENDING => AuthAction::Wait,
        OK => AuthAction::Complete,
        _ => AuthAction::Fail,
    }
}

fn http2_read_action(
    has_buffered_data: bool,
    has_stream: bool,
    end_stream_received: bool,
) -> Http2ReadAction {
    if has_buffered_data {
        Http2ReadAction::ReadBuffered
    } else if !has_stream || end_stream_received {
        Http2ReadAction::ReturnError
    } else {
        Http2ReadAction::Wait
    }
}

fn http2_can_write(has_stream: bool, end_stream_sent: bool) -> bool {
    has_stream && !end_stream_sent
}

fn http2_close_error(status: i32) -> i32 {
    if status == OK {
        ERR_CONNECTION_CLOSED
    } else {
        status
    }
}
