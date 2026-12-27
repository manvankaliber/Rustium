// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use crate::errors::{
    ERR_CONNECTION_CLOSED, ERR_DNS_MALFORMED_RESPONSE, ERR_FAILED, ERR_IO_PENDING, ERR_UNEXPECTED,
};

#[cxx::bridge(namespace = "net::dns_tcp_flow")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Action {
        Pending,
        WriteLength,
        WriteQuery,
        ReadLength,
        DecodeLength,
        ReadResponse,
        Parse,
        Complete,
    }

    struct Step {
        action: Action,
        offset: usize,
        length: usize,
        error: i32,
    }

    extern "Rust" {
        type Flow;
        fn new_flow() -> Box<Flow>;
        fn start(self: &mut Flow, query_size: usize);
        fn pending(self: &Flow) -> bool;
        fn advance(self: &mut Flow, result: i32) -> Step;
        fn query_prefix(self: &Flow) -> [u8; 2];
        fn response_prefix(self: &mut Flow, prefix: &[u8]) -> Step;
        fn response_result(parsed: bool, truncated: bool, rcode_error: i32) -> i32;
    }
}

use ffi::{Action, Step};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Connecting,
    WritingLength,
    WritingQuery,
    ReadingLength,
    ReadingResponse,
}

struct Flow {
    phase: Phase,
    offset: usize,
    query_size: usize,
    response_size: usize,
}

fn new_flow() -> Box<Flow> {
    Box::new(Flow { phase: Phase::Idle, offset: 0, query_size: 0, response_size: 0 })
}

impl Flow {
    fn start(&mut self, query_size: usize) {
        assert!(self.phase == Phase::Idle);
        self.phase = Phase::Connecting;
        self.query_size = query_size;
    }

    fn pending(&self) -> bool {
        self.phase != Phase::Idle
    }

    fn step(&self, action: Action, length: usize) -> Step {
        Step { action, offset: self.offset, length, error: 0 }
    }

    fn complete(&mut self, error: i32) -> Step {
        self.phase = Phase::Idle;
        Step { action: Action::Complete, offset: 0, length: 0, error }
    }

    fn advance(&mut self, result: i32) -> Step {
        if result == ERR_IO_PENDING {
            return self.step(Action::Pending, 0);
        }
        if result < 0 {
            return self.complete(result);
        }
        if self.phase == Phase::Connecting {
            if u16::try_from(self.query_size).is_err() {
                return self.complete(ERR_FAILED);
            }
            self.phase = Phase::WritingLength;
            self.offset = 0;
            return self.step(Action::WriteLength, 2);
        }

        let bytes = usize::try_from(result).unwrap();
        self.offset += bytes;
        match self.phase {
            Phase::WritingLength => {
                if self.offset < 2 {
                    self.step(Action::WriteLength, 2 - self.offset)
                } else {
                    assert_eq!(self.offset, 2);
                    self.phase = Phase::WritingQuery;
                    self.offset = 0;
                    self.step(Action::WriteQuery, self.query_size)
                }
            }
            Phase::WritingQuery => {
                if self.offset < self.query_size {
                    self.step(Action::WriteQuery, self.query_size - self.offset)
                } else {
                    assert_eq!(self.offset, self.query_size);
                    self.phase = Phase::ReadingLength;
                    self.offset = 0;
                    self.step(Action::ReadLength, 2)
                }
            }
            Phase::ReadingLength | Phase::ReadingResponse if bytes == 0 => {
                self.complete(ERR_CONNECTION_CLOSED)
            }
            Phase::ReadingLength => {
                if self.offset < 2 {
                    self.step(Action::ReadLength, 2 - self.offset)
                } else {
                    assert_eq!(self.offset, 2);
                    self.step(Action::DecodeLength, 0)
                }
            }
            Phase::ReadingResponse => {
                if self.offset < self.response_size {
                    self.step(Action::ReadResponse, self.response_size - self.offset)
                } else {
                    assert_eq!(self.offset, self.response_size);
                    self.phase = Phase::Idle;
                    self.step(Action::Parse, self.response_size)
                }
            }
            Phase::Idle | Phase::Connecting => unreachable!("unexpected DNS TCP result"),
        }
    }

    fn query_prefix(&self) -> [u8; 2] {
        u16::try_from(self.query_size).expect("query validated before write").to_be_bytes()
    }

    fn response_prefix(&mut self, prefix: &[u8]) -> Step {
        let size = usize::from(u16::from_be_bytes(prefix.try_into().expect("two-byte prefix")));
        if size < self.query_size {
            return self.complete(ERR_DNS_MALFORMED_RESPONSE);
        }
        self.response_size = size;
        self.offset = 0;
        self.phase = Phase::ReadingResponse;
        self.step(Action::ReadResponse, size)
    }
}

fn response_result(parsed: bool, truncated: bool, rcode_error: i32) -> i32 {
    if !parsed {
        ERR_DNS_MALFORMED_RESPONSE
    } else if truncated {
        ERR_UNEXPECTED
    } else {
        rcode_error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_prefix_query_and_response_without_losing_offsets() {
        let mut flow = new_flow();
        flow.start(4);
        assert_eq!(flow.advance(0).action, Action::WriteLength);
        assert_eq!(flow.query_prefix(), [0, 4]);
        assert_eq!(flow.advance(1).offset, 1);
        assert_eq!(flow.advance(ERR_IO_PENDING).action, Action::Pending);
        assert_eq!(flow.advance(1).action, Action::WriteQuery);
        assert_eq!(flow.advance(3).length, 1);
        assert_eq!(flow.advance(1).action, Action::ReadLength);
        assert_eq!(flow.advance(1).offset, 1);
        assert_eq!(flow.advance(1).action, Action::DecodeLength);
        assert_eq!(flow.response_prefix(&[0, 8]).length, 8);
        assert_eq!(flow.advance(6).offset, 6);
        assert_eq!(flow.advance(2).action, Action::Parse);
        assert!(!flow.pending());
    }

    #[test]
    fn early_eof_and_short_length_are_distinct() {
        let mut flow = new_flow();
        flow.start(10);
        flow.advance(0);
        flow.advance(2);
        flow.advance(10);
        flow.advance(1);
        assert_eq!(flow.advance(0).error, ERR_CONNECTION_CLOSED);
        flow.start(10);
        flow.advance(0);
        flow.advance(2);
        flow.advance(10);
        flow.advance(2);
        assert_eq!(flow.response_prefix(&[0, 9]).error, ERR_DNS_MALFORMED_RESPONSE);
        assert!(!flow.pending());
    }
}
