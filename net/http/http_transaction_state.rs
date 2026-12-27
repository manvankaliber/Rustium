// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Policy and retry accounting only. C++ owns streams, auth controllers, I/O,
// metrics and callbacks; the bridge never borrows them.
#[cxx::bridge(namespace = "net::http_transaction_state")]
mod ffi {
    enum StaleRetry {
        NoRetry,
        Exhausted,
        Retry,
    }
    enum AuthTarget {
        NoChallenge,
        Proxy,
        Server,
    }
    enum StreamEnd {
        CloseUnusable,
        CloseReusable,
        Drain,
    }
    enum AuthDrain {
        Failed,
        Complete,
        Continue,
    }
    enum AuthRestart {
        Drain,
        Reuse,
        Reconnect,
    }
    enum QuicRetry {
        NoRetry,
        RetryBrokenAltSvc,
        RetryWithoutAltSvc,
    }
    extern "Rust" {
        type Policy;
        fn new_policy(
            max_retries: usize,
            max_connection_retries: usize,
            max_restarts: usize,
            max_auth_resets: usize,
        ) -> Box<Policy>;
        fn next_state(self: &Policy) -> u8;
        fn set_next_state(self: &mut Policy, state: u8);
        fn take_next_state(self: &mut Policy) -> u8;
        fn retry_attempts(self: &Policy) -> usize;
        fn connection_retries(self: &Policy) -> usize;
        fn restarts(self: &Policy) -> usize;
        fn first_connection_error(self: &Policy) -> i32;
        fn can_restart(self: &mut Policy) -> bool;
        fn exceeded_retries(self: &Policy) -> bool;
        fn record_retry(self: &mut Policy);
        fn auth_controller_reset_allowed(self: &mut Policy) -> bool;
        fn saw_informational(self: &mut Policy);
        fn reset_response(self: &mut Policy);
        fn stale_retry(self: &Policy, reused: bool, has_headers: bool) -> StaleRetry;
        fn record_connection_error(self: &mut Policy, error: i32);
        fn yield_retry(self: &Policy, feature_enabled: bool, threshold: usize) -> bool;
        fn first_yield(self: &Policy, threshold: usize) -> bool;
        fn can_retry_quic(self: &Policy, has_headers: bool) -> bool;
        fn record_stream_metrics(self: &Policy) -> bool;
        fn retry_reason(error: i32) -> i32;
        fn terminal_result(
            result: i32,
            pending: bool,
            network_changed: bool,
            last_state: u8,
        ) -> i32;
        fn auth_target(status: i32) -> AuthTarget;
        fn headers_result(result: i32, has_headers: bool) -> i32;
        fn tunnel_body_blocked(
            headers_valid: bool,
            has_headers: bool,
            has_stream_request: bool,
        ) -> bool;
        fn body_read_done(result: i32) -> bool;
        fn body_keep_alive(complete: bool, reusable: bool) -> bool;
        fn quic_retry(alt_service_broken: bool, retry_without_alt_service: bool) -> QuicRetry;
        fn stream_end(
            reusable: bool,
            busy: bool,
            forced_close: bool,
            body_complete: bool,
        ) -> StreamEnd;
        fn auth_restart(reusable: bool, body_complete: bool) -> AuthRestart;
        fn auth_drain(result: i32, body_complete: bool) -> AuthDrain;
        fn renew_for_auth(keep_alive: bool, reusable: bool) -> bool;
        fn timeout_retry(status: i32, is_http1: bool, reused: bool) -> bool;
        fn inspect_early_data(status: i32, can_send_early: bool, secure: bool) -> bool;
        fn retry_early_data(valid_ssl_info: bool, accepted: bool) -> bool;
        fn skip_informational(status: i32, websocket: bool) -> bool;
        fn misdirected_retry(
            status: i32,
            ip_pooling: bool,
            alt_services: bool,
            null_body: bool,
        ) -> bool;
        fn method_supported(major: u16, minor: u16, is_put: bool) -> bool;
    }
}
use ffi::{AuthDrain, AuthRestart, AuthTarget, QuicRetry, StaleRetry, StreamEnd};

pub struct Policy {
    next_state: u8,
    max_retries: usize,
    max_connection_retries: usize,
    max_restarts: usize,
    max_auth_resets: usize,
    retries: usize,
    connection_retries: usize,
    restarts: usize,
    auth_resets: usize,
    first_connection_error: i32,
    saw_informational: bool,
}
fn new_policy(
    max_retries: usize,
    max_connection_retries: usize,
    max_restarts: usize,
    max_auth_resets: usize,
) -> Box<Policy> {
    Box::new(Policy {
        next_state: 22,
        max_retries,
        max_connection_retries,
        max_restarts,
        max_auth_resets,
        retries: 0,
        connection_retries: 0,
        restarts: 0,
        auth_resets: 0,
        first_connection_error: 0,
        saw_informational: false,
    })
}
impl Policy {
    fn next_state(&self) -> u8 {
        self.next_state
    }
    fn set_next_state(&mut self, state: u8) {
        assert!(state <= 22);
        self.next_state = state;
    }
    fn take_next_state(&mut self) -> u8 {
        std::mem::replace(&mut self.next_state, 22)
    }
    fn retry_attempts(&self) -> usize {
        self.retries
    }
    fn connection_retries(&self) -> usize {
        self.connection_retries
    }
    fn restarts(&self) -> usize {
        self.restarts
    }
    fn first_connection_error(&self) -> i32 {
        self.first_connection_error
    }
    fn can_restart(&mut self) -> bool {
        self.restarts = self.restarts.wrapping_add(1);
        self.restarts < self.max_restarts
    }
    fn exceeded_retries(&self) -> bool {
        self.retries >= self.max_retries
    }
    fn record_retry(&mut self) {
        self.retries = self.retries.wrapping_add(1);
    }
    fn auth_controller_reset_allowed(&mut self) -> bool {
        self.auth_resets = self.auth_resets.wrapping_add(1);
        self.auth_resets <= self.max_auth_resets
    }
    fn saw_informational(&mut self) {
        self.saw_informational = true;
    }
    fn reset_response(&mut self) {
        self.saw_informational = false;
    }
    fn has_received_response(&self, has_headers: bool) -> bool {
        has_headers || self.saw_informational
    }
    fn stale_retry(&self, reused: bool, has_headers: bool) -> StaleRetry {
        if !reused || self.has_received_response(has_headers) {
            StaleRetry::NoRetry
        } else if self.connection_retries >= self.max_connection_retries {
            StaleRetry::Exhausted
        } else {
            StaleRetry::Retry
        }
    }
    fn record_connection_error(&mut self, error: i32) {
        if self.connection_retries == 0 {
            self.first_connection_error = error;
        }
        self.connection_retries = self.connection_retries.wrapping_add(1);
    }
    fn yield_retry(&self, feature_enabled: bool, threshold: usize) -> bool {
        feature_enabled && self.connection_retries >= threshold
    }
    fn first_yield(&self, threshold: usize) -> bool {
        self.connection_retries == threshold
    }
    fn can_retry_quic(&self, has_headers: bool) -> bool {
        !self.exceeded_retries() && !self.has_received_response(has_headers)
    }
    fn record_stream_metrics(&self) -> bool {
        self.restarts == 0 && self.retries == 0 && self.connection_retries == 0
    }
}
// Numeric error and histogram IDs are guarded by C++ static_asserts.
fn retry_reason(error: i32) -> i32 {
    match error {
        -101 => 4,
        -100 => 5,
        -103 => 6,
        -15 => 7,
        -324 => 8,
        -178 => 9,
        -179 => 10,
        -352 => 11,
        -351 => 12,
        -358 => 16,
        -381 => 17,
        -356 => 18,
        _ => -1,
    }
}
// Values match the persisted TerminalState enum. -1 means do not update it.
fn terminal_result(result: i32, pending: bool, network_changed: bool, last_state: u8) -> i32 {
    if result > 0 || pending {
        return -1;
    }
    if result == 0 {
        return if last_state == 19 { 6 } else { 5 };
    }
    let sent = last_state >= 15;
    if network_changed {
        if sent {
            3
        } else {
            1
        }
    } else if sent {
        4
    } else {
        2
    }
}
fn auth_target(status: i32) -> AuthTarget {
    match status {
        401 => AuthTarget::Server,
        407 => AuthTarget::Proxy,
        _ => AuthTarget::NoChallenge,
    }
}
fn headers_result(result: i32, has_headers: bool) -> i32 {
    if result == -100 && has_headers {
        0
    } else {
        result
    }
}

fn tunnel_body_blocked(headers_valid: bool, has_headers: bool, has_stream_request: bool) -> bool {
    headers_valid && has_headers && has_stream_request
}
fn body_read_done(result: i32) -> bool {
    result <= 0
}
fn body_keep_alive(complete: bool, reusable: bool) -> bool {
    complete && reusable
}

fn quic_retry(alt_service_broken: bool, retry_without_alt_service: bool) -> QuicRetry {
    if alt_service_broken {
        QuicRetry::RetryBrokenAltSvc
    } else if retry_without_alt_service {
        QuicRetry::RetryWithoutAltSvc
    } else {
        QuicRetry::NoRetry
    }
}
fn stream_end(reusable: bool, busy: bool, forced_close: bool, body_complete: bool) -> StreamEnd {
    if !reusable || busy || forced_close {
        StreamEnd::CloseUnusable
    } else if body_complete {
        StreamEnd::CloseReusable
    } else {
        StreamEnd::Drain
    }
}
fn auth_restart(reusable: bool, body_complete: bool) -> AuthRestart {
    if !reusable {
        AuthRestart::Reconnect
    } else if body_complete {
        AuthRestart::Reuse
    } else {
        AuthRestart::Drain
    }
}
fn renew_for_auth(keep_alive: bool, reusable: bool) -> bool {
    keep_alive && reusable
}

fn auth_drain(result: i32, body_complete: bool) -> AuthDrain {
    if result < 0 {
        AuthDrain::Failed
    } else if body_complete {
        AuthDrain::Complete
    } else {
        AuthDrain::Continue
    }
}
fn timeout_retry(status: i32, is_http1: bool, reused: bool) -> bool {
    status == 408 && is_http1 && reused
}
fn inspect_early_data(status: i32, can_send_early: bool, secure: bool) -> bool {
    status == 425 && can_send_early && secure
}
fn retry_early_data(valid_ssl_info: bool, accepted: bool) -> bool {
    valid_ssl_info && accepted
}

fn skip_informational(status: i32, websocket: bool) -> bool {
    status / 100 == 1 && !websocket
}
fn misdirected_retry(status: i32, ip_pooling: bool, alt_services: bool, null_body: bool) -> bool {
    status == 421 && (ip_pooling || alt_services) && !null_body
}
fn method_supported(major: u16, minor: u16, is_put: bool) -> bool {
    (major, minor) >= (1, 0) || !is_put
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_connection_retry_limits_and_first_error() {
        let mut p = new_policy(2, 2, 32, 3);
        assert!(matches!(p.stale_retry(false, false), StaleRetry::NoRetry));
        assert!(matches!(p.stale_retry(true, true), StaleRetry::NoRetry));
        assert!(matches!(p.stale_retry(true, false), StaleRetry::Retry));
        p.record_connection_error(-101);
        assert_eq!(p.first_connection_error(), -101);
        assert!(!p.yield_retry(true, 2));
        p.record_connection_error(-100);
        assert_eq!(p.first_connection_error(), -101);
        assert!(p.yield_retry(true, 2));
        assert!(!p.yield_retry(false, 2));
        assert!(p.first_yield(2));
        assert!(matches!(p.stale_retry(true, false), StaleRetry::Exhausted));
    }
    #[test]
    fn retry_accounting_and_informational_response() {
        let mut p = new_policy(2, 50, 3, 2);
        assert!(p.record_stream_metrics());
        assert!(p.can_restart());
        assert!(p.can_restart());
        assert!(!p.can_restart());
        assert!(!p.record_stream_metrics());
        assert!(p.auth_controller_reset_allowed());
        assert!(p.auth_controller_reset_allowed());
        assert!(!p.auth_controller_reset_allowed());
        assert!(p.can_retry_quic(false));
        p.saw_informational();
        assert!(!p.can_retry_quic(false));
        assert!(!p.can_retry_quic(true));
        assert!(matches!(p.stale_retry(true, false), StaleRetry::NoRetry));
        p.reset_response();
        p.record_retry();
        assert!(p.can_retry_quic(false));
        p.record_retry();
        assert!(!p.can_retry_quic(false));
    }
    #[test]
    fn network_errors_match_histogram_reasons() {
        for (error, reason) in [
            (-101, 4),
            (-100, 5),
            (-103, 6),
            (-15, 7),
            (-324, 8),
            (-178, 9),
            (-179, 10),
            (-352, 11),
            (-351, 12),
            (-358, 16),
            (-381, 17),
            (-356, 18),
        ] {
            assert_eq!(retry_reason(error), reason);
        }
        assert_eq!(retry_reason(0), -1);
        assert_eq!(retry_reason(-1), -1);
    }
    #[test]
    fn response_and_drain_boundaries() {
        assert!(inspect_early_data(425, true, true));
        assert!(!inspect_early_data(425, false, true));
        assert!(!inspect_early_data(425, true, false));
        assert!(!retry_early_data(false, true));
        assert!(retry_early_data(true, true));
        assert!(timeout_retry(408, true, true));
        assert!(!timeout_retry(408, false, true));
        assert!(!timeout_retry(408, true, false));
        assert!(skip_informational(103, false));
        assert!(!skip_informational(101, true));
        assert!(misdirected_retry(421, true, false, false));
        assert!(!misdirected_retry(421, true, true, true));
        assert!(method_supported(0, 9, false));
        assert!(!method_supported(0, 9, true));
        assert!(method_supported(1, 0, true));
        assert!(matches!(stream_end(true,false,false,false), StreamEnd::Drain));
        assert!(matches!(stream_end(true,false,false,true), StreamEnd::CloseReusable));
        assert!(matches!(stream_end(true,true,false,true), StreamEnd::CloseUnusable));
        assert!(matches!(auth_restart(false, false), AuthRestart::Reconnect));
        assert!(matches!(auth_restart(true, false), AuthRestart::Drain));
        assert!(matches!(auth_restart(true, true), AuthRestart::Reuse));
        assert!(!renew_for_auth(true, false));
        assert!(renew_for_auth(true, true));
        assert!(matches!(auth_drain(-2,true), AuthDrain::Failed));
        assert!(matches!(auth_drain(0,true), AuthDrain::Complete));
        assert!(matches!(auth_drain(0,false), AuthDrain::Continue));
        assert!(matches!(quic_retry(true,true), QuicRetry::RetryBrokenAltSvc));
        assert!(matches!(quic_retry(false,true), QuicRetry::RetryWithoutAltSvc));
    }
    #[test]
    fn transaction_operation_lifecycle() {
        let mut p = new_policy(2, 50, 32, 3);
        assert_eq!(p.next_state(), 22);
        p.set_next_state(0);
        assert_eq!(p.take_next_state(), 0);
        assert_eq!(p.next_state(), 22);
        p.set_next_state(21);
        assert_eq!(p.take_next_state(), 21);
    }

    #[test]
    fn final_metrics_and_auth_error_mapping() {
        assert_eq!(terminal_result(-1, true, false, 19), -1);
        assert_eq!(terminal_result(1, false, false, 19), -1);
        assert_eq!(terminal_result(0, false, false, 19), 6);
        assert_eq!(terminal_result(0, false, false, 17), 5);
        assert_eq!(terminal_result(-21, false, true, 14), 1);
        assert_eq!(terminal_result(-21, false, true, 15), 3);
        assert_eq!(terminal_result(-2, false, false, 14), 2);
        assert_eq!(terminal_result(-2, false, false, 15), 4);
        assert!(matches!(auth_target(401), AuthTarget::Server));
        assert!(matches!(auth_target(407), AuthTarget::Proxy));
        assert!(matches!(auth_target(200), AuthTarget::NoChallenge));
        assert_eq!(headers_result(-100, true), 0);
        assert_eq!(headers_result(-100, false), -100);
        assert_eq!(headers_result(-101, true), -101);
    }
    #[test]
    fn tunnel_body_and_last_read() {
        assert!(tunnel_body_blocked(true, true, true));
        assert!(!tunnel_body_blocked(false, true, true));
        assert!(!tunnel_body_blocked(true, false, true));
        assert!(!tunnel_body_blocked(true, true, false));
        assert!(!body_read_done(1));
        assert!(body_read_done(0));
        assert!(body_read_done(-2));
        assert!(!body_keep_alive(false, true));
        assert!(body_keep_alive(true, true));
    }
}
