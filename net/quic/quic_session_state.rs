// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::VecDeque;

#[cxx::bridge(namespace = "net::quic_session_state")]
mod ffi {
    #[repr(u8)]
    enum StreamPhase {
        Idle,
        Wait,
        WaitComplete,
        Open,
        OpenComplete,
    }
    #[repr(u8)]
    enum Retry {
        Restart,
        Cancel,
        GoAway,
        Probe,
    }
    struct RetryPlan {
        action: Retry,
        timeout_micros: i64,
    }
    struct WaitState {
        cause: i32,
        started: i64,
    }
    #[repr(u8)]
    enum ProbeKind {
        Port,
        ServerPreferred,
        Network,
    }
    #[repr(u8)]
    enum NetworkSignal {
        Ignore,
        MigrateWaiting,
        Probe,
    }

    #[repr(u8)]
    enum AttemptKind {
        Unknown,
        Success,
        Failure,
        SocketFailure,
        Ineligible,
        Superseded,
    }
    struct AttemptResult {
        kind: AttemptKind,
        reason: i32,
        net_error: i32,
    }

    extern "Rust" {
        type Attempt;
        fn new_attempt() -> Box<Attempt>;
        fn attempt_result(self: &Attempt) -> AttemptResult;
        fn set_result(self: &mut Attempt, kind: AttemptKind, reason: i32, net_error: i32) -> bool;

        type Session;
        fn new_session(default_network: i64) -> Box<Session>;
        fn queue_request(self: &mut Session, id: usize);
        fn cancel_request(self: &mut Session, id: usize) -> bool;
        fn pending_count(self: &Session) -> usize;
        fn take_request(self: &mut Session) -> usize;
        fn next_stream_allowed(
            self: &Session,
            encrypted: bool,
            peer_goaway: bool,
            connected: bool,
        ) -> bool;
        fn going_away(self: &Session) -> bool;
        fn set_going_away(self: &mut Session, value: bool);

        fn default_network(self: &Session) -> i64;
        fn set_default_network(self: &mut Session, network: i64);
        fn migration_cause(self: &Session) -> i32;
        fn set_migration_cause(self: &mut Session, cause: i32);
        fn set_pending_write_migration(self: &mut Session, pending: bool);
        fn send_after_migration(self: &Session) -> bool;
        fn set_send_after_migration(self: &mut Session, send: bool);

        fn wait_state(self: &Session) -> WaitState;
        fn begin_wait(self: &mut Session, cause: i32, start_timer: bool, now: i64);
        fn clear_wait(self: &mut Session) -> WaitState;
        fn waiting(self: &Session) -> bool;
        fn network_connected(
            self: &Session,
            current: i64,
            network: i64,
            path_degrading: bool,
        ) -> NetworkSignal;
        fn probe_kind(cause: i32) -> ProbeKind;
        fn writer_generation(self: &Session) -> u64;
        fn writer_replaced(self: &mut Session);
        fn allow_posted_write_migration(self: &Session, generation: u64) -> bool;
        fn set_immediate_migration(self: &mut Session, pending: bool);
        fn ignore_reads(self: &Session) -> bool;
        fn mark_ignore_reads(self: &mut Session);
        fn take_ignored_reads(self: &mut Session) -> bool;
        fn migration_attempted(self: &Session) -> bool;
        fn migration_succeeded(self: &Session) -> bool;
        fn begin_migration(self: &mut Session);
        fn finish_migration(self: &mut Session);
        fn timeout_error(cause: i32) -> i32;

        fn prepare_retry(self: &mut Session);
        fn reset_retry(self: &mut Session);
        fn increment_retry(self: &mut Session);
        fn retry_count(self: &Session) -> i32;
        fn retry_plan(self: &Session, current: i64, maximum_micros: i64) -> RetryPlan;
        fn write_limit_reached(self: &Session, current: i64, maximum: i32) -> bool;
        fn path_limit_reached(self: &Session, current: i64, maximum: i32) -> bool;
        fn count_write_migration(self: &mut Session);
        fn count_path_migration(self: &mut Session);
        fn reset_write_migrations(self: &mut Session);
        fn reset_migration_counts(self: &mut Session);

        type StreamRequest;
        fn new_stream_request() -> Box<StreamRequest>;
        fn phase(self: &StreamRequest) -> StreamPhase;
        fn start(self: &mut StreamRequest);
        fn queue_websocket(self: &mut StreamRequest);
        fn step(self: &mut StreamRequest, result: i32) -> StreamPhase;
        fn continue_request(self: &StreamRequest, result: i32) -> bool;

        // Zero-RTT can release the connect callback without confirming queued
        // stream requests, which remain gated on the one-RTT notification.
        fn handshake_result(
            started: bool,
            confirmed: bool,
            requires_confirmation: bool,
            encryption_established: bool,
        ) -> i32;
    }
}

use ffi::{Retry, RetryPlan, StreamPhase, WaitState};

const UNKNOWN: i32 = 0;
const NETWORK_MADE_DEFAULT: i32 = 3;
const MIGRATE_BACK: i32 = 4;
const WAIT_AFTER_DISCONNECT: i32 = 10;
const NOT_WAITING: i32 = -1;

pub struct Session {
    order: VecDeque<usize>,
    going_away: bool,
    network: i64,
    cause: i32,
    pending_write: bool,
    send_after: bool,
    wait: WaitState,
    retries: i32,
    write_migrations: i32,
    path_migrations: i32,
    writer_generation: u64,
    immediate_migration: bool,
    ignore_reads: bool,
    attempted: bool,
    succeeded: bool,
}

fn new_session(default_network: i64) -> Box<Session> {
    Box::new(Session {
        order: VecDeque::new(),
        going_away: false,
        network: default_network,
        cause: UNKNOWN,
        pending_write: false,
        send_after: false,
        wait: WaitState { cause: NOT_WAITING, started: 0 },
        retries: 0,
        write_migrations: 0,
        path_migrations: 0,
        writer_generation: 0,
        immediate_migration: false,
        ignore_reads: false,
        attempted: false,
        succeeded: false,
    })
}

impl Session {
    fn network_connected(
        &self,
        current: i64,
        network: i64,
        path_degrading: bool,
    ) -> ffi::NetworkSignal {
        use ffi::NetworkSignal;
        if self.waiting() {
            if current == network {
                NetworkSignal::Ignore
            } else {
                NetworkSignal::MigrateWaiting
            }
        } else if path_degrading {
            NetworkSignal::Probe
        } else {
            NetworkSignal::Ignore
        }
    }

    fn writer_generation(&self) -> u64 {
        self.writer_generation
    }
    fn writer_replaced(&mut self) {
        self.writer_generation = self.writer_generation.wrapping_add(1);
    }
    fn allow_posted_write_migration(&self, generation: u64) -> bool {
        generation == self.writer_generation && !self.immediate_migration
    }
    fn set_immediate_migration(&mut self, pending: bool) {
        self.immediate_migration = pending;
    }
    fn ignore_reads(&self) -> bool {
        self.ignore_reads
    }
    fn mark_ignore_reads(&mut self) {
        self.ignore_reads = true;
    }
    fn take_ignored_reads(&mut self) -> bool {
        std::mem::take(&mut self.ignore_reads)
    }
    fn migration_attempted(&self) -> bool {
        self.attempted
    }
    fn migration_succeeded(&self) -> bool {
        self.succeeded
    }
    fn begin_migration(&mut self) {
        self.attempted = true;
        self.succeeded = false;
    }
    fn finish_migration(&mut self) {
        self.succeeded = true;
    }

    fn queue_request(&mut self, id: usize) {
        assert_ne!(id, 0);
        self.order.push_back(id);
    }
    fn cancel_request(&mut self, id: usize) -> bool {
        let Some(pos) = self.order.iter().position(|&entry| entry == id) else {
            return false;
        };
        self.order.remove(pos);
        true
    }
    fn pending_count(&self) -> usize {
        self.order.len()
    }
    fn take_request(&mut self) -> usize {
        self.order.pop_front().unwrap_or(0)
    }
    fn next_stream_allowed(&self, encrypted: bool, peer_goaway: bool, connected: bool) -> bool {
        !self.order.is_empty() && encrypted && !peer_goaway && !self.going_away && connected
    }
    fn going_away(&self) -> bool {
        self.going_away
    }
    fn set_going_away(&mut self, value: bool) {
        self.going_away = value;
    }

    fn default_network(&self) -> i64 {
        self.network
    }
    fn set_default_network(&mut self, network: i64) {
        self.network = network;
    }
    fn migration_cause(&self) -> i32 {
        self.cause
    }
    fn set_migration_cause(&mut self, cause: i32) {
        self.cause = cause;
    }
    fn set_pending_write_migration(&mut self, pending: bool) {
        self.pending_write = pending;
    }
    fn send_after_migration(&self) -> bool {
        self.send_after
    }
    fn set_send_after_migration(&mut self, send: bool) {
        self.send_after = send;
    }

    fn wait_state(&self) -> WaitState {
        WaitState { cause: self.wait.cause, started: self.wait.started }
    }
    fn begin_wait(&mut self, cause: i32, start_timer: bool, now: i64) {
        self.wait.cause = cause;
        if start_timer {
            assert_eq!(self.wait.started, 0);
            self.wait.started = now;
        }
    }
    fn clear_wait(&mut self) -> WaitState {
        std::mem::replace(&mut self.wait, WaitState { cause: NOT_WAITING, started: 0 })
    }
    fn waiting(&self) -> bool {
        self.wait.cause != NOT_WAITING
    }

    fn prepare_retry(&mut self) {
        if self.cause != NETWORK_MADE_DEFAULT {
            self.cause = MIGRATE_BACK;
        }
        self.reset_retry();
    }
    fn reset_retry(&mut self) {
        self.retries = 0;
    }
    fn increment_retry(&mut self) {
        self.retries = self.retries.saturating_add(1);
    }
    fn retry_count(&self) -> i32 {
        self.retries
    }
    fn retry_plan(&self, current: i64, maximum_micros: i64) -> RetryPlan {
        let timeout_micros = 1_000_000_i64
            .checked_mul(
                1_i64.checked_shl(self.retries as u32).filter(|&n| n > 0).unwrap_or(i64::MAX),
            )
            .unwrap_or(i64::MAX);
        let action = if self.pending_write {
            Retry::Restart
        } else if self.network == current {
            Retry::Cancel
        } else if timeout_micros > maximum_micros {
            Retry::GoAway
        } else {
            Retry::Probe
        };
        RetryPlan { action, timeout_micros }
    }

    fn write_limit_reached(&self, current: i64, maximum: i32) -> bool {
        current == self.network && self.write_migrations >= maximum
    }
    fn path_limit_reached(&self, current: i64, maximum: i32) -> bool {
        current == self.network && self.path_migrations >= maximum
    }
    fn count_write_migration(&mut self) {
        self.write_migrations = self.write_migrations.saturating_add(1);
    }
    fn count_path_migration(&mut self) {
        self.path_migrations = self.path_migrations.saturating_add(1);
    }
    fn reset_write_migrations(&mut self) {
        self.write_migrations = 0;
    }
    fn reset_migration_counts(&mut self) {
        self.write_migrations = 0;
        self.path_migrations = 0;
    }
}

fn probe_kind(cause: i32) -> ffi::ProbeKind {
    match cause {
        6 => ffi::ProbeKind::Port,
        8 => ffi::ProbeKind::ServerPreferred,
        _ => ffi::ProbeKind::Network,
    }
}

fn timeout_error(cause: i32) -> i32 {
    if cause == WAIT_AFTER_DISCONNECT {
        crate::errors::ERR_INTERNET_DISCONNECTED
    } else {
        crate::errors::ERR_NETWORK_CHANGED
    }
}

pub struct StreamRequest(StreamPhase);
fn new_stream_request() -> Box<StreamRequest> {
    Box::new(StreamRequest(StreamPhase::Idle))
}
impl StreamRequest {
    fn phase(&self) -> StreamPhase {
        self.0
    }
    fn start(&mut self) {
        self.0 = StreamPhase::Wait;
    }
    fn queue_websocket(&mut self) {
        self.0 = StreamPhase::OpenComplete;
    }
    // Return the native effect to execute after committing the next phase.
    fn step(&mut self, result: i32) -> StreamPhase {
        let phase = self.0;
        self.0 = match phase {
            StreamPhase::Wait => StreamPhase::WaitComplete,
            StreamPhase::WaitComplete if result >= 0 => StreamPhase::Open,
            StreamPhase::Open => StreamPhase::OpenComplete,
            _ => StreamPhase::Idle,
        };
        phase
    }
    fn continue_request(&self, result: i32) -> bool {
        !matches!(self.0, StreamPhase::Idle) && result != crate::errors::ERR_IO_PENDING
    }
}

fn handshake_result(
    started: bool,
    confirmed: bool,
    requires_confirmation: bool,
    encryption_established: bool,
) -> i32 {
    if !started {
        crate::errors::ERR_QUIC_HANDSHAKE_FAILED
    } else if confirmed || (!requires_confirmation && encryption_established) {
        0
    } else {
        crate::errors::ERR_IO_PENDING
    }
}

pub struct Attempt(ffi::AttemptResult);
fn new_attempt() -> Box<Attempt> {
    Box::new(Attempt(ffi::AttemptResult {
        kind: ffi::AttemptKind::Unknown,
        reason: 0,
        net_error: 0,
    }))
}
impl Attempt {
    fn attempt_result(&self) -> ffi::AttemptResult {
        ffi::AttemptResult { kind: self.0.kind, reason: self.0.reason, net_error: self.0.net_error }
    }
    fn set_result(&mut self, kind: ffi::AttemptKind, reason: i32, net_error: i32) -> bool {
        if !matches!(self.0.kind, ffi::AttemptKind::Unknown) {
            return false;
        }
        self.0 = ffi::AttemptResult { kind, reason, net_error };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_and_immediate_migration_invalidate_posted_work() {
        let mut session = new_session(4);
        let old = session.writer_generation();
        assert!(session.allow_posted_write_migration(old));
        session.writer_replaced();
        assert!(!session.allow_posted_write_migration(old));
        let current = session.writer_generation();
        session.set_immediate_migration(true);
        assert!(!session.allow_posted_write_migration(current));
        session.set_immediate_migration(false);
        assert!(session.allow_posted_write_migration(current));
        session.begin_wait(10, true, 10);
        assert!(matches!(session.network_connected(4,4,true),ffi::NetworkSignal::Ignore));
        assert!(matches!(session.network_connected(4,5,true),ffi::NetworkSignal::MigrateWaiting));
        session.clear_wait();
        assert!(matches!(session.network_connected(4,5,true),ffi::NetworkSignal::Probe));
    }
    #[test]
    fn cancellation_keeps_order_and_wait_signal_keeps_original_start() {
        let mut session = new_session(1);
        for id in 1..=4 {
            session.queue_request(id);
        }
        assert!(session.cancel_request(2));
        assert_eq!(session.take_request(), 1);
        assert_eq!(session.take_request(), 3);
        assert!(!session.cancel_request(2));
        assert_eq!(session.take_request(), 4);
        session.begin_wait(10, true, 10);
        session.begin_wait(11, false, 20);
        let previous = session.clear_wait();
        assert_eq!((previous.cause, previous.started), (11, 10));
        assert!(!session.waiting());
    }
    #[test]
    fn pending_migration_and_default_recovery_preempt_retry_limit() {
        let mut session = new_session(1);
        for _ in 0..127 {
            session.increment_retry();
        }
        assert!(matches!(session.retry_plan(2, 0).action, Retry::GoAway));
        assert!(matches!(session.retry_plan(1, 0).action, Retry::Cancel));
        session.set_pending_write_migration(true);
        assert!(matches!(session.retry_plan(1, 0).action, Retry::Restart));
    }
}
