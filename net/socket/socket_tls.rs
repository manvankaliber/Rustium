// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Lifecycle and completion rules shared by client and server TLS sockets.
//! The TLS provider, certificate verification, native buffers, and all
//! user callbacks stay on the owning sequence in the socket adapter.

use crate::errors::{ERR_CONNECTION_CLOSED, ERR_IO_PENDING};
use ffi::{Handshake, Peek, ReadResult, Ready};

#[cxx::bridge(namespace = "net::socket_tls")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Handshake {
        Wait,
        Return,
        FinishClient,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum Peek {
        Skip,
        EarlyData,
        Payload,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum Ready {
        Idle,
        Handshake,
        Read,
        Notify,
        Write,
    }
    struct ReadResult {
        present: bool,
        value: i32,
        provider_error: i32,
    }

    extern "Rust" {
        type Session;
        fn new_session() -> Box<Session>;
        fn disconnected(self: &Session) -> bool;
        fn disconnect(self: &mut Session);
        fn begin(self: &mut Session, confirming: bool);
        fn enter_handshake(self: &mut Session);
        fn handshake_result(self: &mut Session, result: i32, server: bool) -> Handshake;
        fn awaiting_handshake(self: &Session) -> bool;
        fn confirming(self: &Session) -> bool;
        fn finish_confirmation(self: &mut Session);
        fn established(self: &mut Session);
        fn connected(self: &Session) -> bool;
        fn was_used(self: &Session) -> bool;
        fn note_transfer(self: &mut Session, bytes: i32);
        fn take_deferred(self: &mut Session) -> ReadResult;
        fn finish_read(
            self: &mut Session,
            bytes: usize,
            failed: bool,
            result: i32,
            provider_error: i32,
        ) -> i32;
        fn peek(self: &Session, early_data: bool, disabled: bool) -> Peek;
        fn early_data_result(self: &mut Session, result: i32);
        fn peek_result(self: &mut Session, wants_io: bool);
        fn server_ready(self: &Session, writing: bool, has_buffer: bool, notify: bool) -> Ready;
        fn read_ready(has_buffer: bool, notify: bool) -> Ready;
        fn handshake_details(
            tls13: bool,
            resumed: bool,
            false_start: bool,
            early: bool,
            retry: bool,
        ) -> u8;
    }
}

#[derive(Default)]
pub struct Session {
    waiting: bool,
    confirming: bool,
    connected: bool,
    disconnected: bool,
    used: bool,
    early_handled: bool,
    peek_complete: bool,
    deferred: Option<(i32, i32)>,
}

fn new_session() -> Box<Session> {
    Box::default()
}

impl Session {
    fn disconnected(&self) -> bool {
        self.disconnected
    }
    fn disconnect(&mut self) {
        self.disconnected = true;
        self.waiting = false;
        self.deferred = None;
    }
    fn begin(&mut self, confirming: bool) {
        self.confirming = confirming;
        self.waiting = true;
    }
    fn enter_handshake(&mut self) {
        // A provider operation can synchronously reenter readiness callbacks.
        // Consume its step before entering BoringSSL.
        assert!(self.waiting);
        self.waiting = false;
    }
    fn handshake_result(&mut self, result: i32, server: bool) -> Handshake {
        if result == ERR_IO_PENDING {
            self.waiting = true;
            return Handshake::Wait;
        }
        if result < 0 || self.confirming {
            return Handshake::Return;
        }
        // The server marks itself established only after processing the
        // peer certificate and the provider's actual success indication.
        if server {
            Handshake::Return
        } else {
            Handshake::FinishClient
        }
    }
    fn awaiting_handshake(&self) -> bool {
        self.waiting
    }
    fn confirming(&self) -> bool {
        self.confirming
    }
    fn finish_confirmation(&mut self) {
        self.confirming = false;
    }
    fn established(&mut self) {
        self.connected = true;
    }
    fn connected(&self) -> bool {
        self.connected && !self.disconnected
    }
    fn note_transfer(&mut self, bytes: i32) {
        self.used |= bytes > 0;
    }
    fn was_used(&self) -> bool {
        self.used
    }

    fn take_deferred(&mut self) -> ReadResult {
        let saved = self.deferred.take();
        let (value, provider_error) = saved.unwrap_or_default();
        ReadResult { present: saved.is_some(), value, provider_error }
    }

    fn finish_read(&mut self, bytes: usize, failed: bool, result: i32, provider_error: i32) -> i32 {
        // Preserve the client socket's compatibility handling of an unclean
        // TCP shutdown. The server socket has a different EOF convention.
        let result = if result == ERR_CONNECTION_CLOSED { 0 } else { result };
        if bytes == 0 {
            return result;
        }
        // Already decrypted bytes win. A transient lack of data is retried
        // against the transport on the next call, never replayed as an error.
        if failed && result != ERR_IO_PENDING {
            self.deferred = Some((result, provider_error));
        }
        bytes.try_into().expect("TLS read exceeded the caller's int length")
    }

    fn peek(&self, early_data: bool, disabled: bool) -> Peek {
        if !self.connected() {
            Peek::Skip
        } else if early_data && !self.early_handled {
            Peek::EarlyData
        } else if disabled || self.peek_complete {
            Peek::Skip
        } else {
            Peek::Payload
        }
    }
    fn early_data_result(&mut self, result: i32) {
        if result != ERR_IO_PENDING {
            self.early_handled = true;
            self.peek_complete |= result != 0;
        }
    }
    fn peek_result(&mut self, wants_io: bool) {
        self.peek_complete = !wants_io;
    }

    fn server_ready(&self, writing: bool, has_buffer: bool, notify: bool) -> Ready {
        if self.waiting {
            Ready::Handshake
        } else if !writing {
            read_ready(has_buffer, notify)
        } else if has_buffer {
            Ready::Write
        } else {
            Ready::Idle
        }
    }
}

fn read_ready(has_buffer: bool, notify: bool) -> Ready {
    if has_buffer {
        Ready::Read
    } else if notify {
        Ready::Notify
    } else {
        Ready::Idle
    }
}

// Persisted SSLHandshakeDetails values. Slots 3 and 4 are retired.
fn handshake_details(
    tls13: bool,
    resumed: bool,
    false_start: bool,
    early: bool,
    retry: bool,
) -> u8 {
    match (tls13, resumed, false_start, early, retry) {
        (false, true, ..) => 1,
        (false, false, true, ..) => 2,
        (false, ..) => 0,
        (true, _, _, true, _) => 5,
        (true, resumed, _, false, retry) => 6 + u8::from(resumed) + 2 * u8::from(retry),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::ERR_FAILED;

    #[test]
    fn handshake_consumed_before_reentry_and_confirmation_does_not_repeat_setup() {
        let mut s = new_session();
        s.begin(false);
        s.enter_handshake();
        assert!(!s.awaiting_handshake());
        assert_eq!(s.handshake_result(ERR_IO_PENDING, false), Handshake::Wait);
        s.enter_handshake();
        assert_eq!(s.handshake_result(0, false), Handshake::FinishClient);
        assert!(!s.connected());
        s.established();
        s.begin(true);
        s.enter_handshake();
        assert_eq!(s.handshake_result(0, false), Handshake::Return);
        assert!(s.confirming());
        s.finish_confirmation();
        assert!(s.connected());
        s.disconnect();
        assert!(!s.connected());
    }

    #[test]
    fn payload_precedes_terminal_status_but_pending_is_never_replayed() {
        for error in [ERR_FAILED, ERR_IO_PENDING, 0, ERR_CONNECTION_CLOSED] {
            let mut s = new_session();
            assert_eq!(s.finish_read(9, true, error, 77), 9);
            let d = s.take_deferred();
            assert_eq!(d.present, error != ERR_IO_PENDING);
            let mapped = if error == ERR_CONNECTION_CLOSED { 0 } else { error };
            if d.present {
                assert_eq!((d.value, d.provider_error), (mapped, 77));
            }
            assert!(!s.take_deferred().present);
            assert_eq!(s.finish_read(0, true, error, 78), mapped);
        }
    }

    #[test]
    fn server_readiness_and_early_data_progress() {
        let mut s = new_session();
        s.begin(false);
        assert_eq!(s.server_ready(false, true, true), Ready::Handshake);
        s.enter_handshake();
        s.established();
        assert_eq!(s.handshake_result(0, true), Handshake::Return);
        assert!(s.connected());
        assert_eq!(s.server_ready(false, false, true), Ready::Notify);
        assert_eq!(s.server_ready(true, true, true), Ready::Write);
        assert_eq!(s.server_ready(false, false, false), Ready::Idle);
        s.early_data_result(ERR_IO_PENDING);
        assert_eq!(s.peek(true, true), Peek::EarlyData);
        s.early_data_result(0);
        assert_eq!(s.peek(true, true), Peek::Skip);
        s.peek_result(true);
        assert_eq!(s.peek(true, false), Peek::Payload);
        s.peek_result(false);
        assert_eq!(s.peek(true, false), Peek::Skip);
    }

    #[test]
    fn persisted_histogram_values() {
        for (resume, retry, value) in
            [(false, false, 6), (true, false, 7), (false, true, 8), (true, true, 9)]
        {
            assert_eq!(handshake_details(true, resume, false, false, retry), value);
            assert_eq!(handshake_details(true, resume, false, true, retry), 5);
        }
        assert_eq!(handshake_details(false, true, true, false, false), 1);
        assert_eq!(handshake_details(false, false, true, false, false), 2);
        assert_eq!(handshake_details(false, false, false, false, false), 0);
    }
}
