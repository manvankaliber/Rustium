// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// State and I/O decisions shared by the multiplexed WebSocket adapters. Native
// code owns streams, buffers, callbacks, weak pointers and event-loop tasks.
#[cxx::bridge(namespace = "net::websocket_adapter")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum ReadAction {
        Buffered,
        Closed,
        Wait,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum QuicWrite {
        Written,
        Closed,
        Wait,
    }
    extern "Rust" {
        type State;
        fn new_state(initial_error: i32) -> Box<State>;
        fn headers_sent(self: &State) -> bool;
        fn mark_headers_sent(self: &mut State);
        fn read_action(self: &State, buffered: bool, alive: bool) -> ReadAction;
        fn can_write(self: &State, alive: bool) -> bool;
        fn sent_fin(self: &mut State, fin: bool);
        fn received_fin(self: &mut State);
        fn set_error(self: &mut State, error: i32);
        fn error(self: &State) -> i32;
        fn set_write_length(self: &mut State, length: i32);
        fn write_length(self: &State) -> i32;
        fn quic_write(
            alive: bool,
            final_write: bool,
            error: i32,
            closed_error: i32,
            can_accept: bool,
        ) -> QuicWrite;
    }
}
use ffi::{QuicWrite, ReadAction};
pub struct State {
    headers_sent: bool,
    sent_fin: bool,
    received_fin: bool,
    error: i32,
    write_length: i32,
}
fn new_state(initial_error: i32) -> Box<State> {
    Box::new(State {
        headers_sent: false,
        sent_fin: false,
        received_fin: false,
        error: initial_error,
        write_length: 0,
    })
}
impl State {
    fn headers_sent(&self) -> bool {
        self.headers_sent
    }
    fn mark_headers_sent(&mut self) {
        self.headers_sent = true;
    }
    fn read_action(&self, buffered: bool, alive: bool) -> ReadAction {
        if buffered {
            ReadAction::Buffered
        } else if !alive || self.received_fin {
            ReadAction::Closed
        } else {
            ReadAction::Wait
        }
    }
    fn can_write(&self, alive: bool) -> bool {
        alive && !self.sent_fin
    }
    fn sent_fin(&mut self, fin: bool) {
        self.sent_fin = fin;
    }
    fn received_fin(&mut self) {
        self.received_fin = true;
    }
    fn set_error(&mut self, error: i32) {
        self.error = error;
    }
    fn error(&self) -> i32 {
        self.error
    }
    fn set_write_length(&mut self, length: i32) {
        self.write_length = length;
    }
    fn write_length(&self) -> i32 {
        self.write_length
    }
}
fn quic_write(
    alive: bool,
    final_write: bool,
    error: i32,
    closed_error: i32,
    can_accept: bool,
) -> QuicWrite {
    if !alive {
        if final_write && error == closed_error {
            QuicWrite::Written
        } else {
            QuicWrite::Closed
        }
    } else if can_accept {
        QuicWrite::Written
    } else {
        QuicWrite::Wait
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn buffered_reads_precede_close_and_fin_only_closes_read_side() {
        let mut s = new_state(-100);
        assert_eq!(s.read_action(false, true), ReadAction::Wait);
        s.received_fin();
        assert_eq!(s.read_action(true, true), ReadAction::Buffered);
        assert_eq!(s.read_action(false, true), ReadAction::Closed);
        assert!(s.can_write(true));
        s.sent_fin(true);
        assert!(!s.can_write(true));
        assert_eq!(s.read_action(true, false), ReadAction::Buffered);
    }
    #[test]
    fn quic_synchronous_close_and_backpressure() {
        assert_eq!(quic_write(false, true, -100, -100, false), QuicWrite::Written);
        assert_eq!(quic_write(false, false, -100, -100, false), QuicWrite::Closed);
        assert_eq!(quic_write(false, true, -101, -100, false), QuicWrite::Closed);
        assert_eq!(quic_write(true, true, -100, -100, false), QuicWrite::Wait);
        assert_eq!(quic_write(true, false, -100, -100, true), QuicWrite::Written);
    }
}
