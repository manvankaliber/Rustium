// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Scheduling state for a delayed stream. Native code owns buffers, timers,
//! and callbacks, and applies each returned action after the borrow ends.

use crate::errors::{ERR_CONNECTION_CLOSED, ERR_IO_PENDING};
use ffi::{DrainAction, ReadAction, ReadPlan, WriteAction, WriteChunk, WritePlan};

#[cxx::bridge(namespace = "net::delayed_stream")]
mod ffi {
    enum ReadAction {
        Wait,
        RequestGrant,
        Pull,
        CompleteRead,
        CompleteReady,
    }
    struct ReadPlan {
        action: ReadAction,
        value: i32,
    }
    enum DrainAction {
        Wait,
        Throttle,
        Pull,
    }
    enum WriteAction {
        Stop,
        RetryChunk,
        DropQueued,
        Complete,
        Drain,
    }
    struct WritePlan {
        action: WriteAction,
        result: i32,
        notify: bool,
    }
    struct WriteChunk {
        total: i32,
        offset: i32,
    }

    extern "Rust" {
        type StreamState;
        fn new_stream_state(
            rtt_us: i64,
            throttle_read: bool,
            throttle_write: bool,
        ) -> Box<StreamState>;
        fn begin_connect(self: &mut StreamState) -> bool;
        fn connect_delay(self: &StreamState, elapsed_us: i64) -> i64;
        fn finish_connect(self: &mut StreamState);
        fn connect_pending(self: &StreamState) -> bool;
        fn disconnected(self: &mut StreamState);
        fn note_result(self: &mut StreamState, result: i32);
        fn was_used(self: &StreamState) -> bool;

        fn read_passthrough(self: &StreamState) -> bool;
        fn fast_read_limit(self: &StreamState, ready: bool, max_bytes: i32) -> i32;
        fn read_terminal(self: &StreamState, empty: bool) -> i32;
        fn read_disconnected(self: &StreamState, connected: bool, empty: bool) -> bool;
        fn begin_read(self: &mut StreamState, ready_only: bool, length: i32, active: bool);
        fn read_plan(self: &StreamState, ready: bool, empty: bool) -> ReadPlan;
        fn finish_read(self: &mut StreamState, result: i32, ready_only: bool);
        fn consume_grant(self: &mut StreamState, bytes: i32);
        fn cancel_ready_read(self: &mut StreamState);
        fn start_download_grant(self: &mut StreamState, bytes: i32) -> bool;
        fn download_granted(self: &mut StreamState, bytes: i32);
        fn schedule_read(self: &StreamState, full: bool, space_notification: bool) -> bool;
        fn enter_read_loop(self: &mut StreamState) -> bool;
        fn leave_read_loop(self: &mut StreamState, previous: bool);
        fn next_inner_read(self: &mut StreamState, space: usize, capacity: i32) -> i32;
        fn inner_read_result(self: &mut StreamState, result: i32);
        fn continue_read_loop(self: &StreamState) -> bool;

        fn write_passthrough(self: &StreamState) -> bool;
        fn accept_write(self: &mut StreamState, accepted: i32, length: i32, active: bool) -> bool;
        fn stashed_write_len(self: &StreamState) -> i32;
        fn finish_stashed_write(self: &mut StreamState) -> bool;
        fn drain_action(self: &StreamState, ready: bool) -> DrainAction;
        fn start_upload_grant(self: &mut StreamState, bytes: i32) -> bool;
        fn upload_granted(self: &mut StreamState);
        fn begin_write_chunk(self: &mut StreamState, bytes: i32);
        fn submit_write_chunk(self: &mut StreamState) -> WriteChunk;
        fn inner_write_result(self: &mut StreamState, result: i32) -> WritePlan;
        fn after_write_chunk(self: &mut StreamState, empty: bool) -> WritePlan;
    }
}

#[derive(Clone, Copy)]
enum Read {
    Idle,
    Data(i32),
    Ready,
}

#[derive(Clone, Copy)]
enum Write {
    Idle,
    Stashed(i32),
    Buffered(i32),
}

pub struct StreamState {
    rtt_us: i64,
    throttle_read: bool,
    throttle_write: bool,
    connect_pending: bool,
    reconnecting: bool,
    used: bool,
    read: Read,
    terminal_read: Option<i32>,
    inner_read_pending: bool,
    processing_read: bool,
    download_pending: bool,
    download_grant: i32,
    write: Write,
    inner_write_pending: bool,
    write_total: i32,
    write_offset: i32,
    upload_pending: bool,
}

fn new_stream_state(rtt_us: i64, throttle_read: bool, throttle_write: bool) -> Box<StreamState> {
    Box::new(StreamState::new(rtt_us, throttle_read, throttle_write))
}

impl StreamState {
    fn new(rtt_us: i64, throttle_read: bool, throttle_write: bool) -> Self {
        Self {
            rtt_us,
            throttle_read,
            throttle_write,
            connect_pending: false,
            reconnecting: false,
            used: false,
            read: Read::Idle,
            terminal_read: None,
            inner_read_pending: false,
            processing_read: false,
            download_pending: false,
            download_grant: 0,
            write: Write::Idle,
            inner_write_pending: false,
            write_total: 0,
            write_offset: 0,
            upload_pending: false,
        }
    }

    fn begin_connect(&mut self) -> bool {
        assert!(!self.connect_pending);
        if self.reconnecting {
            self.used = false;
            self.reconnecting = false;
        }
        self.connect_pending = self.rtt_us > 0;
        self.connect_pending
    }

    fn connect_delay(&self, elapsed_us: i64) -> i64 {
        // TimeDelta::Max represents positive infinity, not a finite duration.
        if self.rtt_us == i64::MAX {
            return i64::MAX;
        }
        self.rtt_us.saturating_sub(elapsed_us).max(0)
    }

    fn finish_connect(&mut self) {
        self.connect_pending = false;
    }
    fn connect_pending(&self) -> bool {
        self.connect_pending
    }

    fn disconnected(&mut self) {
        let used = self.used;
        *self = Self::new(self.rtt_us, self.throttle_read, self.throttle_write);
        self.used = used;
        self.reconnecting = true;
    }

    fn note_result(&mut self, result: i32) {
        self.used |= result > 0;
    }
    fn was_used(&self) -> bool {
        self.used
    }

    fn read_passthrough(&self) -> bool {
        self.rtt_us <= 0 && !self.throttle_read
    }

    fn fast_read_limit(&self, ready: bool, max_bytes: i32) -> i32 {
        if !ready {
            0
        } else if self.throttle_read {
            max_bytes.min(self.download_grant)
        } else {
            max_bytes
        }
    }

    fn read_terminal(&self, empty: bool) -> i32 {
        if empty {
            self.terminal_read.unwrap_or(ERR_IO_PENDING)
        } else {
            ERR_IO_PENDING
        }
    }

    fn read_disconnected(&self, connected: bool, empty: bool) -> bool {
        !connected && empty && self.terminal_read.is_none()
    }

    fn begin_read(&mut self, ready_only: bool, length: i32, active: bool) {
        self.read = if !active {
            Read::Idle
        } else if ready_only {
            Read::Ready
        } else {
            Read::Data(length)
        };
    }

    fn read_plan(&self, ready: bool, empty: bool) -> ReadPlan {
        let (limit, complete) = match self.read {
            Read::Idle => return ReadPlan { action: ReadAction::Wait, value: 0 },
            Read::Data(length) => (length, ReadAction::CompleteRead),
            Read::Ready => (i32::MAX, ReadAction::CompleteReady),
        };
        if ready {
            if self.throttle_read && self.download_grant == 0 {
                return if self.download_pending {
                    ReadPlan { action: ReadAction::Wait, value: 0 }
                } else {
                    ReadPlan { action: ReadAction::RequestGrant, value: limit }
                };
            }
            return match self.read {
                Read::Ready => ReadPlan { action: complete, value: 0 },
                _ => {
                    ReadPlan { action: ReadAction::Pull, value: self.fast_read_limit(true, limit) }
                }
            };
        }
        if let Some(result) = self.terminal_read.filter(|_| empty) {
            return ReadPlan { action: complete, value: result };
        }
        ReadPlan { action: ReadAction::Wait, value: 0 }
    }

    fn finish_read(&mut self, result: i32, ready_only: bool) {
        self.read = Read::Idle;
        if !ready_only {
            if result > 0 {
                self.consume_grant(result);
            } else {
                self.download_grant = 0;
            }
        }
    }

    fn consume_grant(&mut self, bytes: i32) {
        self.download_grant = (self.download_grant - bytes).max(0);
    }

    fn cancel_ready_read(&mut self) {
        if matches!(self.read, Read::Ready) {
            self.read = Read::Idle;
        }
        self.download_grant = 0;
        self.download_pending = false;
    }

    fn start_download_grant(&mut self, bytes: i32) -> bool {
        if self.download_pending || bytes == 0 {
            return false;
        }
        self.download_pending = true;
        true
    }

    fn download_granted(&mut self, bytes: i32) {
        self.download_pending = false;
        self.download_grant = bytes;
    }

    fn schedule_read(&self, full: bool, space_notification: bool) -> bool {
        !self.inner_read_pending
            && self.terminal_read.is_none()
            && (space_notification || (!self.processing_read && !self.download_pending && !full))
    }

    fn enter_read_loop(&mut self) -> bool {
        assert!(!self.inner_read_pending && self.terminal_read.is_none());
        std::mem::replace(&mut self.processing_read, true)
    }

    fn leave_read_loop(&mut self, previous: bool) {
        self.processing_read = previous;
    }

    fn next_inner_read(&mut self, space: usize, capacity: i32) -> i32 {
        let size = space.min(capacity as usize) as i32;
        self.inner_read_pending = size > 0;
        size
    }

    fn inner_read_result(&mut self, result: i32) {
        self.inner_read_pending = false;
        if result <= 0 {
            self.terminal_read = Some(result);
        }
    }

    fn continue_read_loop(&self) -> bool {
        self.terminal_read.is_none() && !self.download_pending
    }

    fn write_passthrough(&self) -> bool {
        self.rtt_us <= 0 && !self.throttle_write
    }

    fn accept_write(&mut self, accepted: i32, length: i32, active: bool) -> bool {
        self.write = if !active {
            Write::Idle
        } else if accepted == 0 {
            Write::Stashed(length)
        } else if accepted == length {
            Write::Buffered(accepted)
        } else {
            Write::Idle
        };
        accepted == 0 || accepted == length
    }

    fn stashed_write_len(&self) -> i32 {
        if let Write::Stashed(length) = self.write {
            length
        } else {
            0
        }
    }

    fn finish_stashed_write(&mut self) -> bool {
        if matches!(self.write, Write::Stashed(_)) {
            self.write = Write::Idle;
            true
        } else {
            false
        }
    }

    fn drain_action(&self, ready: bool) -> DrainAction {
        if self.inner_write_pending || !ready {
            DrainAction::Wait
        } else if self.throttle_write {
            DrainAction::Throttle
        } else {
            DrainAction::Pull
        }
    }

    fn start_upload_grant(&mut self, bytes: i32) -> bool {
        if self.upload_pending || bytes == 0 {
            return false;
        }
        self.upload_pending = true;
        true
    }

    fn upload_granted(&mut self) {
        self.upload_pending = false;
    }

    fn begin_write_chunk(&mut self, bytes: i32) {
        self.write_total = bytes;
        self.write_offset = 0;
    }

    fn submit_write_chunk(&mut self) -> WriteChunk {
        assert!(self.write_total > self.write_offset);
        self.inner_write_pending = true;
        WriteChunk { total: self.write_total, offset: self.write_offset }
    }

    fn inner_write_result(&mut self, mut result: i32) -> WritePlan {
        self.inner_write_pending = false;
        let remaining = self.write_total - self.write_offset;
        if result == 0 && remaining > 0 {
            result = ERR_CONNECTION_CLOSED;
        }
        if result < 0 {
            self.write_total = 0;
            self.write_offset = 0;
            let notify = !matches!(std::mem::replace(&mut self.write, Write::Idle), Write::Idle);
            return WritePlan { action: WriteAction::DropQueued, result, notify };
        }
        if result < remaining {
            self.write_offset += result;
            return WritePlan { action: WriteAction::RetryChunk, result: 0, notify: false };
        }
        self.write_total = 0;
        self.write_offset = 0;
        WritePlan { action: WriteAction::Drain, result: 0, notify: false }
    }

    fn after_write_chunk(&mut self, empty: bool) -> WritePlan {
        if empty {
            if let Write::Buffered(result) = self.write {
                self.write = Write::Idle;
                return WritePlan { action: WriteAction::Complete, result, notify: true };
            }
        }
        WritePlan { action: WriteAction::Stop, result: 0, notify: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_resets_usage_only_on_connect_and_accounts_elapsed_time() {
        let mut s = new_stream_state(30, false, false);
        assert!(s.begin_connect());
        assert_eq!(s.connect_delay(12), 18);
        assert_eq!(s.connect_delay(35), 0);
        s.finish_connect();
        s.note_result(1);
        s.disconnected();
        assert!(s.was_used());
        assert!(s.begin_connect());
        assert!(!s.was_used());
        s.finish_connect();
        assert!(!s.read_passthrough() && !s.write_passthrough());
    }

    #[test]
    fn read_if_ready_holds_grant_for_next_read_and_data_precedes_eof() {
        let mut s = new_stream_state(0, true, false);
        s.begin_read(true, 1, true);
        let plan = s.read_plan(true, false);
        assert!(plan.action == ReadAction::RequestGrant);
        assert_eq!(plan.value, i32::MAX);
        assert!(s.start_download_grant(8));
        assert!(!s.start_download_grant(8));
        assert!(s.read_plan(true, false).action == ReadAction::Wait);
        s.download_granted(8);
        assert!(s.read_plan(true, false).action == ReadAction::CompleteReady);
        s.finish_read(0, true);
        assert_eq!(s.fast_read_limit(true, 3), 3);
        s.consume_grant(3);
        s.inner_read_result(0);
        assert_eq!(s.read_terminal(false), ERR_IO_PENDING);
        s.begin_read(false, 10, true);
        let plan = s.read_plan(true, false);
        assert!(plan.action == ReadAction::Pull);
        assert_eq!(plan.value, 5);
        s.finish_read(5, false);
        assert_eq!(s.read_terminal(true), 0);
        assert!(!s.schedule_read(false, true));
    }

    #[test]
    fn synchronous_short_writes_retry_the_suffix_and_fail_once() {
        let mut s = new_stream_state(1, false, false);
        assert!(s.accept_write(8, 8, true));
        s.begin_write_chunk(8);
        for offset in 0..7 {
            let part = s.submit_write_chunk();
            assert_eq!(part.offset, offset);
            assert!(s.inner_write_result(1).action == WriteAction::RetryChunk);
        }
        let _ = s.submit_write_chunk();
        let failure = s.inner_write_result(0);
        assert!(failure.notify && failure.action == WriteAction::DropQueued);
        assert_eq!(failure.result, ERR_CONNECTION_CLOSED);
        assert!(!s.after_write_chunk(true).notify);
        assert!(s.accept_write(0, 4, true));
        assert_eq!(s.stashed_write_len(), 4);
        assert!(!s.after_write_chunk(true).notify);
        assert!(s.finish_stashed_write());
        assert!(!s.finish_stashed_write());
    }
}
