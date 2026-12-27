// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Transport-independent handshake decisions. C++ owns headers, request and
// response objects, crypto primitives, callbacks and transport resources.
#[cxx::bridge(namespace = "net::websocket_handshake")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Transport {
        Http1,
        Http2,
        Http3,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum StatusAction {
        Upgrade,
        Authentication,
        Invalid,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum RequestAction {
        Upgrade,
        Authentication,
        ProxyAuthentication,
        Failure,
        MultiplexedFailure,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum ValidationStep {
        Upgrade,
        Accept,
        Connection,
        Status,
        Subprotocol,
        Extensions,
        Success,
        Failure,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum UpgradeAction {
        MissingStream,
        NotReadable,
        Ready,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum HeaderRead {
        Closed,
        Validate,
        Wait,
    }

    extern "Rust" {
        fn response_status(transport: Transport, code: i32) -> StatusAction;
        fn request_response(transport: Transport, code: i32) -> RequestAction;
        // count is 0 for missing, 1 for one value, 2 for multiple values.
        fn validate_upgrade(count: u8, value: &[u8]) -> Vec<u8>;
        fn validate_accept(count: u8, actual: &[u8], expected: &[u8]) -> Vec<u8>;
        fn validate_connection(present: bool, contains_upgrade: bool) -> Vec<u8>;
        fn validate_status_line(status_line: &[u8]) -> bool;

        type Validation;
        fn new_validation(transport: Transport) -> Box<Validation>;
        fn next(self: &mut Validation, previous_ok: bool) -> ValidationStep;
        fn result(self: &Validation) -> u8;

        type RequestState;
        fn new_request_state() -> Box<RequestState>;
        fn prepare_upgrade(
            self: &mut RequestState,
            has_stream: bool,
            can_read: bool,
        ) -> UpgradeAction;
        fn upgrade_succeeded(self: &RequestState) -> bool;

        type MultiplexedState;
        fn new_multiplexed_state() -> Box<MultiplexedState>;
        fn read_headers(self: &MultiplexedState) -> HeaderRead;
        fn headers_complete(self: &MultiplexedState) -> bool;
        fn received_headers(self: &mut MultiplexedState);
        fn closed(self: &mut MultiplexedState, error: i32);
        fn close_error(self: &MultiplexedState) -> i32;
    }
}
use ffi::{HeaderRead, RequestAction, StatusAction, Transport, UpgradeAction, ValidationStep};

fn response_status(transport: Transport, code: i32) -> StatusAction {
    if code == 401 || code == 407 {
        StatusAction::Authentication
    } else if (transport == Transport::Http1 && code == 101)
        || (transport != Transport::Http1 && code == 200)
    {
        StatusAction::Upgrade
    } else {
        StatusAction::Invalid
    }
}
fn request_response(transport: Transport, code: i32) -> RequestAction {
    if transport != Transport::Http1 {
        if code == 200 {
            RequestAction::Upgrade
        } else {
            RequestAction::MultiplexedFailure
        }
    } else {
        match code {
            101 => RequestAction::Upgrade,
            401 => RequestAction::Authentication,
            407 => RequestAction::ProxyAuthentication,
            _ => RequestAction::Failure,
        }
    }
}

fn single_failure(count: u8, header: &[u8]) -> Vec<u8> {
    match count {
        0 => [b"'".as_slice(), header, b"' header is missing"].concat(),
        1 => Vec::new(),
        _ => [b"'".as_slice(), header, b"' header must not appear more than once in a response"]
            .concat(),
    }
}
fn validate_upgrade(count: u8, value: &[u8]) -> Vec<u8> {
    let failure = single_failure(count, b"Upgrade");
    if !failure.is_empty() {
        return failure;
    }
    if !value.eq_ignore_ascii_case(b"websocket") {
        return [b"'Upgrade' header value is not 'WebSocket': ".as_slice(), value].concat();
    }
    Vec::new()
}
fn validate_accept(count: u8, actual: &[u8], expected: &[u8]) -> Vec<u8> {
    let failure = single_failure(count, b"Sec-WebSocket-Accept");
    if !failure.is_empty() {
        return failure;
    }
    if actual != expected {
        return b"Incorrect 'Sec-WebSocket-Accept' header value".to_vec();
    }
    Vec::new()
}
fn validate_connection(present: bool, contains_upgrade: bool) -> Vec<u8> {
    if !present {
        b"'Connection' header is missing".to_vec()
    } else if !contains_upgrade {
        b"'Connection' header value must contain 'Upgrade'".to_vec()
    } else {
        Vec::new()
    }
}
fn validate_status_line(status_line: &[u8]) -> bool {
    status_line == b"HTTP/1.1 200"
}

#[derive(Clone, Copy)]
enum Phase {
    Start,
    Upgrade,
    Accept,
    Connection,
    Status,
    Subprotocol,
    Extensions,
    Done,
}
pub struct Validation {
    transport: Transport,
    phase: Phase,
    result: u8,
}
fn new_validation(transport: Transport) -> Box<Validation> {
    Box::new(Validation { transport, phase: Phase::Start, result: 0 })
}
impl Validation {
    fn failure(&mut self, h1: u8, h2: u8, h3: u8) -> ValidationStep {
        self.result = match self.transport {
            Transport::Http1 => h1,
            Transport::Http2 => h2,
            _ => h3,
        };
        self.phase = Phase::Done;
        ValidationStep::Failure
    }
    fn next(&mut self, previous_ok: bool) -> ValidationStep {
        match self.phase {
            Phase::Start if self.transport == Transport::Http1 => {
                self.phase = Phase::Upgrade;
                ValidationStep::Upgrade
            }
            Phase::Start => {
                self.phase = Phase::Status;
                ValidationStep::Status
            }
            Phase::Upgrade if previous_ok => {
                self.phase = Phase::Accept;
                ValidationStep::Accept
            }
            Phase::Upgrade => self.failure(4, 12, 18),
            Phase::Accept if previous_ok => {
                self.phase = Phase::Connection;
                ValidationStep::Connection
            }
            Phase::Accept => self.failure(5, 12, 18),
            Phase::Connection if previous_ok => {
                self.phase = Phase::Subprotocol;
                ValidationStep::Subprotocol
            }
            Phase::Connection => self.failure(6, 12, 18),
            Phase::Status if previous_ok => {
                self.phase = Phase::Subprotocol;
                ValidationStep::Subprotocol
            }
            Phase::Status => self.failure(1, 12, 18),
            Phase::Subprotocol if previous_ok => {
                self.phase = Phase::Extensions;
                ValidationStep::Extensions
            }
            Phase::Subprotocol => self.failure(7, 13, 19),
            Phase::Extensions if previous_ok => {
                self.result = match self.transport {
                    Transport::Http1 => 10,
                    Transport::Http2 => 16,
                    _ => 22,
                };
                self.phase = Phase::Done;
                ValidationStep::Success
            }
            Phase::Extensions => self.failure(8, 14, 20),
            Phase::Done => ValidationStep::Failure,
        }
    }
    fn result(&self) -> u8 {
        self.result
    }
}

pub struct RequestState {
    upgraded: bool,
}
fn new_request_state() -> Box<RequestState> {
    Box::new(RequestState { upgraded: false })
}
impl RequestState {
    fn prepare_upgrade(&mut self, has_stream: bool, can_read: bool) -> UpgradeAction {
        if !has_stream {
            UpgradeAction::MissingStream
        } else if !can_read {
            UpgradeAction::NotReadable
        } else {
            self.upgraded = true;
            UpgradeAction::Ready
        }
    }
    fn upgrade_succeeded(&self) -> bool {
        self.upgraded
    }
}

pub struct MultiplexedState {
    closed: bool,
    error: i32,
    received: bool,
}
fn new_multiplexed_state() -> Box<MultiplexedState> {
    Box::new(MultiplexedState { closed: false, error: 0, received: false })
}
impl MultiplexedState {
    fn read_headers(&self) -> HeaderRead {
        if self.closed {
            HeaderRead::Closed
        } else if self.received {
            HeaderRead::Validate
        } else {
            HeaderRead::Wait
        }
    }
    fn headers_complete(&self) -> bool {
        self.received
    }
    fn received_headers(&mut self) {
        self.received = true;
    }
    fn closed(&mut self, error: i32) {
        self.closed = true;
        self.error = error;
    }
    fn close_error(&self) -> i32 {
        self.error
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_and_auth_are_transport_specific() {
        for t in [Transport::Http1, Transport::Http2, Transport::Http3] {
            assert_eq!(response_status(t, 401), StatusAction::Authentication);
            assert_eq!(response_status(t, 407), StatusAction::Authentication);
            assert_eq!(response_status(t, 500), StatusAction::Invalid);
            assert_eq!(response_status(t, if t == Transport::Http1 {101} else {200}), StatusAction::Upgrade);
        }
        assert_eq!(response_status(Transport::Http1, 200), StatusAction::Invalid);
        assert_eq!(response_status(Transport::Http2, 101), StatusAction::Invalid);
        assert_eq!(request_response(Transport::Http1, 407), RequestAction::ProxyAuthentication);
        assert_eq!(request_response(Transport::Http3, 407), RequestAction::MultiplexedFailure);
    }
    #[test]
    fn header_rules_preserve_bytes_and_precedence() {
        assert_eq!(validate_upgrade(0, b""), b"'Upgrade' header is missing".to_vec());
        assert_eq!(validate_upgrade(2, b"websocket"), b"'Upgrade' header must not appear more than once in a response".to_vec());
        assert_eq!(validate_upgrade(1, b"WebSocket"), Vec::<u8>::new());
        assert_eq!(validate_upgrade(1, &[0xff]), [b"'Upgrade' header value is not 'WebSocket': ".as_slice(), &[0xff]].concat());
        assert_eq!(validate_accept(1, b"abc", b"ABC"), b"Incorrect 'Sec-WebSocket-Accept' header value".to_vec());
        assert_eq!(validate_connection(false, true), b"'Connection' header is missing".to_vec());
        assert!(!validate_status_line(b"HTTP/1.1 200 OK"));
        assert!(validate_status_line(b"HTTP/1.1 200"));
    }
    #[test]
    fn protocol_validation_order_and_results() {
        let mut h1 = new_validation(Transport::Http1);
        assert_eq!(h1.next(true), ValidationStep::Upgrade);
        assert_eq!(h1.next(true), ValidationStep::Accept);
        assert_eq!(h1.next(false), ValidationStep::Failure);
        assert_eq!(h1.result(), 5);
        for (t, fail, success) in [(Transport::Http2, 14, 16), (Transport::Http3, 20, 22)] {
            for ok in [false, true] {
                let mut v = new_validation(t);
                assert_eq!(v.next(true), ValidationStep::Status);
                assert_eq!(v.next(true), ValidationStep::Subprotocol);
                assert_eq!(v.next(true), ValidationStep::Extensions);
                assert_eq!(v.next(ok), if ok { ValidationStep::Success } else { ValidationStep::Failure });
                assert_eq!(v.result(), if ok { success } else { fail });
            }
        }
    }
    #[test]
    fn every_failure_stage_maps_to_transport_histogram() {
        let cases = [
            (Transport::Http1, vec![ValidationStep::Upgrade, ValidationStep::Accept,
                 ValidationStep::Connection, ValidationStep::Subprotocol, ValidationStep::Extensions],
                 vec![4, 5, 6, 7, 8], 10),
            (Transport::Http2, vec![ValidationStep::Status, ValidationStep::Subprotocol,
                 ValidationStep::Extensions], vec![12, 13, 14], 16),
            (Transport::Http3, vec![ValidationStep::Status, ValidationStep::Subprotocol,
                 ValidationStep::Extensions], vec![18, 19, 20], 22),
        ];
        for (transport, stages, results, success) in cases {
            for failed in 0..stages.len() {
                let mut v = new_validation(transport);
                for expected in &stages[..=failed] {
                    assert_eq!(v.next(true), *expected);
                }
                assert_eq!(v.next(false), ValidationStep::Failure);
                assert_eq!(v.result(), results[failed]);
            }
            let mut v = new_validation(transport);
            for expected in stages {
                assert_eq!(v.next(true), expected);
            }
            assert_eq!(v.next(true), ValidationStep::Success);
            assert_eq!(v.result(), success);
        }
    }

    #[test]
    fn request_upgrade_marks_success_only_after_readability() {
        let mut r = new_request_state();
        assert_eq!(r.prepare_upgrade(false, false), UpgradeAction::MissingStream);
        assert!(!r.upgrade_succeeded());
        assert_eq!(r.prepare_upgrade(true, false), UpgradeAction::NotReadable);
        assert!(!r.upgrade_succeeded());
        assert_eq!(r.prepare_upgrade(true, true), UpgradeAction::Ready);
        assert!(r.upgrade_succeeded());
    }

    #[test]
    fn close_before_headers_retains_error_and_wins_over_late_headers() {
        let mut s = new_multiplexed_state();
        s.closed(-123);
        assert_eq!(s.read_headers(), HeaderRead::Closed);
        assert!(!s.headers_complete());
        assert_eq!(s.close_error(), -123);
        s.received_headers();
        assert!(s.headers_complete());
        assert_eq!(s.read_headers(), HeaderRead::Closed);
        assert_eq!(s.close_error(), -123);
    }

    #[test]
    fn close_takes_precedence_over_received_headers() {
        let mut s = new_multiplexed_state();
        assert_eq!(s.read_headers(), HeaderRead::Wait);
        s.received_headers();
        assert_eq!(s.read_headers(), HeaderRead::Validate);
        s.closed(-100);
        assert_eq!(s.read_headers(), HeaderRead::Closed);
        assert!(s.headers_complete());
        assert_eq!(s.close_error(), -100);
    }
}
