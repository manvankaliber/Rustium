// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use crate::errors::{
    ERR_CONNECTION_REFUSED, ERR_DNS_MALFORMED_RESPONSE, ERR_DNS_SERVER_REQUIRES_TCP,
    ERR_IO_PENDING, ERR_MSG_TOO_BIG,
};

#[cxx::bridge(namespace = "net::dns_udp_flow")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Action {
        Pending,
        ConnectFailure,
        Write,
        Read,
        Parse,
        Complete,
    }

    struct Step {
        action: Action,
        result: i32,
    }

    extern "Rust" {
        type Flow;
        fn new_flow() -> Box<Flow>;
        fn start(self: &mut Flow, query_size: i32);
        fn pending(self: &Flow) -> bool;
        fn advance(self: &mut Flow, result: i32) -> Step;
        fn read_size(self: &Flow) -> i32;
        fn result(parsed: bool, truncated: bool, rcode_error: i32) -> i32;
    }
}

use ffi::{Action, Step};

#[derive(PartialEq)]
enum Phase {
    Idle,
    Connecting,
    Writing,
    Reading,
}

struct Flow {
    phase: Phase,
    query_size: i32,
    read_size: i32,
}

fn new_flow() -> Box<Flow> {
    Box::new(Flow { phase: Phase::Idle, query_size: 0, read_size: 0 })
}

impl Flow {
    fn start(&mut self, query_size: i32) {
        assert!(self.phase == Phase::Idle);
        self.phase = Phase::Connecting;
        self.query_size = query_size;
    }

    fn pending(&self) -> bool {
        self.phase != Phase::Idle
    }
    fn read_size(&self) -> i32 {
        self.read_size
    }

    fn advance(&mut self, result: i32) -> Step {
        let action = if result == ERR_IO_PENDING {
            return Step { action: Action::Pending, result };
        } else {
            match std::mem::replace(&mut self.phase, Phase::Idle) {
                Phase::Connecting if result != 0 => {
                    return Step { action: Action::ConnectFailure, result: ERR_CONNECTION_REFUSED };
                }
                Phase::Connecting => {
                    self.phase = Phase::Writing;
                    Action::Write
                }
                Phase::Writing | Phase::Reading if result < 0 => Action::Complete,
                Phase::Writing if result != self.query_size => {
                    return Step { action: Action::Complete, result: ERR_MSG_TOO_BIG };
                }
                Phase::Writing => {
                    self.phase = Phase::Reading;
                    Action::Read
                }
                Phase::Reading => {
                    self.read_size = result;
                    Action::Parse
                }
                Phase::Idle => unreachable!("unexpected DNS UDP completion"),
            }
        };
        Step { action, result }
    }
}

fn result(parsed: bool, truncated: bool, rcode_error: i32) -> i32 {
    if !parsed {
        ERR_DNS_MALFORMED_RESPONSE
    } else if truncated {
        ERR_DNS_SERVER_REQUIRES_TCP
    } else {
        rcode_error
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_write_is_never_retried_as_another_datagram() {
        let mut flow = new_flow();
        flow.start(16);
        assert_eq!(flow.advance(0).action, Action::Write);
        assert_eq!(flow.advance(ERR_IO_PENDING).action, Action::Pending);
        let short = flow.advance(15);
        assert_eq!(short.action, Action::Complete);
        assert_eq!(short.result, ERR_MSG_TOO_BIG);
        assert!(!flow.pending());
    }

    #[test]
    fn parsed_truncation_selects_tcp_but_invalid_reply_does_not() {
        let mut flow = new_flow();
        flow.start(16);
        flow.advance(0);
        assert_eq!(flow.advance(16).action, Action::Read);
        assert_eq!(flow.advance(7).action, Action::Parse);
        assert_eq!(flow.read_size(), 7);
        assert_eq!(result(false, true, 0), ERR_DNS_MALFORMED_RESPONSE);
        assert_eq!(result(true, true, 0), ERR_DNS_SERVER_REQUIRES_TCP);
    }
}
