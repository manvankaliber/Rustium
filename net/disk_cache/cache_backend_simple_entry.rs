// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Sequence-owned Simple cache entry lifecycle and operation ordering.
//! Native state holds the operation payloads and worker-thread resources.

#[allow(dead_code)]
#[path = "../base/net_error_rust_ids.rs"]
mod errors;

use errors::{ERR_FAILED, ERR_INVALID_ARGUMENT};
use std::collections::VecDeque;

#[cxx::bridge(namespace = "disk_cache::simple_entry_state")]
mod ffi {
    extern "Rust" {
        type EntryState;
        fn new_entry_state() -> Box<EntryState>;
        fn enqueue(self: &mut EntryState) -> usize;
        fn take_ready(self: &mut EntryState) -> usize;
        fn queued(self: &EntryState) -> usize;
        fn state(self: &EntryState) -> u8;
        fn set_state(self: &mut EntryState, state: u8);
        fn doom(self: &EntryState) -> u8;
        fn set_doom(self: &mut EntryState, state: u8);
        fn pending_doom(self: &EntryState) -> u8;
        fn set_pending_doom(self: &mut EntryState, state: u8);
        fn reset_entry(self: &mut EntryState);
        fn return_entry(self: &mut EntryState);
        fn close_entry(self: &mut EntryState) -> bool;
        fn open_count(self: &EntryState) -> i32;
        fn can_optimistically_create(self: &EntryState, enabled: bool) -> bool;
        fn ready_without_queue(self: &EntryState) -> bool;
        fn read_len(self: &EntryState, offset: i64, size: i64, length: i32) -> i32;
        fn validate_write(
            index: i32,
            streams: i32,
            offset: i64,
            length: i32,
            has_buffer: bool,
            max_backend: i64,
            max_stream: i64,
        ) -> i32;
    }
}

const UNINITIALIZED: u8 = 0;
const READY: u8 = 1;
const IO_PENDING: u8 = 2;
const FAILURE: u8 = 3;
const DOOM_COMPLETED: u8 = 2;

pub struct EntryState {
    state: u8,
    doom: u8,
    pending_doom: u8,
    open_count: i32,
    next_operation: usize,
    queue: VecDeque<usize>,
}

fn new_entry_state() -> Box<EntryState> {
    Box::new(EntryState {
        state: UNINITIALIZED,
        doom: 0,
        pending_doom: 0,
        open_count: 0,
        next_operation: 0,
        queue: VecDeque::new(),
    })
}

impl EntryState {
    fn enqueue(&mut self) -> usize {
        self.next_operation =
            self.next_operation.checked_add(1).expect("cache operation IDs exhausted");
        self.queue.push_back(self.next_operation);
        self.next_operation
    }

    fn take_ready(&mut self) -> usize {
        if self.state == IO_PENDING {
            0
        } else {
            self.queue.pop_front().unwrap_or(0)
        }
    }

    fn queued(&self) -> usize {
        self.queue.len()
    }
    fn state(&self) -> u8 {
        self.state
    }
    fn set_state(&mut self, state: u8) {
        self.state = state;
    }
    fn doom(&self) -> u8 {
        self.doom
    }
    fn set_doom(&mut self, state: u8) {
        self.doom = state;
    }
    fn pending_doom(&self) -> u8 {
        self.pending_doom
    }
    fn set_pending_doom(&mut self, state: u8) {
        self.pending_doom = state;
    }

    fn reset_entry(&mut self) {
        self.state = if self.doom == DOOM_COMPLETED { FAILURE } else { UNINITIALIZED };
    }

    fn return_entry(&mut self) {
        self.open_count = self.open_count.checked_add(1).expect("cache open count exhausted");
    }

    fn close_entry(&mut self) -> bool {
        assert!(self.open_count > 0);
        self.open_count -= 1;
        self.open_count == 0
    }

    fn open_count(&self) -> i32 {
        self.open_count
    }

    fn can_optimistically_create(&self, enabled: bool) -> bool {
        enabled && self.state == UNINITIALIZED && self.queue.is_empty()
    }

    fn ready_without_queue(&self) -> bool {
        self.state == READY && self.queue.is_empty()
    }

    fn read_len(&self, offset: i64, size: i64, length: i32) -> i32 {
        if self.state == FAILURE || self.state == UNINITIALIZED {
            return ERR_FAILED;
        }
        debug_assert_eq!(self.state, READY);
        if offset >= size || length == 0 {
            return 0;
        }
        i64::from(length).min(size - offset) as i32
    }
}

fn validate_write(
    index: i32,
    streams: i32,
    offset: i64,
    length: i32,
    has_buffer: bool,
    max_backend: i64,
    max_stream: i64,
) -> i32 {
    if !(0..streams).contains(&index) || offset < 0 || length < 0 || (!has_buffer && length != 0) {
        return ERR_INVALID_ARGUMENT;
    }
    let Some(end) = offset.checked_add(i64::from(length)) else { return ERR_FAILED };
    if end > max_backend || end > max_stream {
        return ERR_FAILED;
    }
    if index == 0 && end > i64::from(i32::MAX) {
        return ERR_INVALID_ARGUMENT;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connects_close_and_racing_doom_to_existing_queue() {
        let mut entry = new_entry_state();
        assert!(entry.can_optimistically_create(true));
        entry.return_entry();
        entry.return_entry();
        entry.set_state(IO_PENDING);
        let write = entry.enqueue();
        assert!(!entry.close_entry());
        assert!(entry.close_entry());
        let close = entry.enqueue();
        let doom = entry.enqueue();
        assert_eq!(entry.take_ready(), 0);
        entry.set_state(READY);
        assert_eq!(entry.take_ready(), write);
        assert_eq!(entry.take_ready(), close);
        entry.set_doom(DOOM_COMPLETED);
        entry.reset_entry();
        assert_eq!(entry.state(), FAILURE);
        assert_eq!(entry.take_ready(), doom);
        assert_eq!(entry.read_len(0, 5, 5), ERR_FAILED);
    }

    #[test]
    fn enforces_stream_zero_limits_after_global_write_limits() {
        let end = i64::from(i32::MAX) + 1;
        assert_eq!(validate_write(0, 3, end, 0, false, i64::MAX, end), ERR_INVALID_ARGUMENT);
        assert_eq!(validate_write(0, 3, end, 0, false, end - 1, end), ERR_FAILED);
        assert_eq!(validate_write(1, 3, end, 0, false, i64::MAX, end), 0);
        assert_eq!(validate_write(1, 3, i64::MAX, 1, true, i64::MAX, i64::MAX), ERR_FAILED);
    }
}
