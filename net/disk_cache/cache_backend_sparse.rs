// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Blockfile's sparse I/O cursor and 1 KiB block geometry. Disk entry,
//! serialized bitmap, logging and callback references remain native.

#[allow(dead_code)]
#[path = "../base/net_error_rust_ids.rs"]
mod errors;

use errors::{ERR_CACHE_OPERATION_NOT_SUPPORTED, ERR_INVALID_ARGUMENT};

#[cxx::bridge(namespace = "disk_cache::sparse_state")]
mod ffi {
    struct Admission {
        started: bool,
        result: i32,
        len: i32,
    }
    struct Cursor {
        operation: u8,
        offset: i64,
        remaining: i32,
        result: i32,
        child_offset: i32,
        child_len: i32,
        pending: bool,
        finished: bool,
        aborted: bool,
        range_found: bool,
    }

    struct Allocation {
        update: bool,
        first: i32,
        last: i32,
        partial_block: i32,
        partial_len: i32,
    }

    extern "Rust" {
        type SparseState;
        fn new_sparse_state(max_end: i64, child_size: i32, block_size: i32) -> Box<SparseState>;
        fn cursor(self: &SparseState) -> Cursor;
        fn start(
            self: &mut SparseState,
            operation: u8,
            offset: i64,
            len: i32,
            has_buffer: bool,
        ) -> Admission;
        fn clear_range(self: &mut SparseState);
        fn cancel(self: &mut SparseState);
        fn take_abort(self: &mut SparseState) -> bool;
        fn finish(self: &mut SparseState) -> i32;
        fn begin_child(self: &mut SparseState) -> bool;
        fn verify_child(
            self: &mut SparseState,
            words: &[u32],
            last_block: i32,
            last_len: i32,
        ) -> bool;
        fn submitted_child(self: &mut SparseState);
        fn pend_child(self: &mut SparseState) -> bool;
        fn advance(self: &mut SparseState, count: i32) -> bool;
        fn allocation(
            self: &SparseState,
            count: i32,
            words: &[u32],
            partial_block: i32,
            partial_len: i32,
        ) -> Allocation;
        fn available_range(
            self: &mut SparseState,
            words: &[u32],
            partial_block: i32,
            partial_len: i32,
        ) -> i32;
    }
}

const IDLE: u8 = 0;
const READ: u8 = 1;
const WRITE: u8 = 2;
const RANGE: u8 = 3;

pub struct SparseState {
    cursor: ffi::Cursor,
    max_end: i64,
    child_size: i32,
    block_size: i32,
}

fn new_sparse_state(max_end: i64, child_size: i32, block_size: i32) -> Box<SparseState> {
    Box::new(SparseState {
        cursor: ffi::Cursor {
            operation: IDLE,
            offset: 0,
            remaining: 0,
            result: 0,
            child_offset: 0,
            child_len: 0,
            pending: false,
            finished: false,
            aborted: false,
            range_found: false,
        },
        max_end,
        child_size,
        block_size,
    })
}

fn bit(words: &[u32], index: i32) -> bool {
    words[index as usize / 32] & (1_u32 << (index % 32)) != 0
}

fn next_bit(words: &[u32], mut start: i32, end: i32, value: bool) -> i32 {
    while start < end {
        let index = start / 32;
        let shift = start % 32;
        let word = words[index as usize];
        let desired = if value { word } else { !word };
        let matching = desired & (u32::MAX << shift);
        if matching != 0 {
            return (index * 32 + matching.trailing_zeros() as i32).min(end);
        }
        start = (index + 1) * 32;
    }
    end
}

impl SparseState {
    fn cursor(&self) -> ffi::Cursor {
        let c = &self.cursor;
        ffi::Cursor {
            operation: c.operation,
            offset: c.offset,
            remaining: c.remaining,
            result: c.result,
            child_offset: c.child_offset,
            child_len: c.child_len,
            pending: c.pending,
            finished: c.finished,
            aborted: c.aborted,
            range_found: c.range_found,
        }
    }

    fn start(&mut self, operation: u8, offset: i64, len: i32, has_buffer: bool) -> ffi::Admission {
        let reject = |result| ffi::Admission { started: false, result, len: 0 };
        if self.cursor.operation != IDLE {
            return reject(ERR_CACHE_OPERATION_NOT_SUPPORTED);
        }
        if offset < 0 || len < 0 {
            return reject(ERR_INVALID_ARGUMENT);
        }
        let end = match offset.checked_add(i64::from(len)) {
            Some(end) => end,
            None if operation == WRITE => return reject(ERR_INVALID_ARGUMENT),
            None => i64::MAX,
        };
        if offset >= self.max_end {
            return reject(if operation == RANGE { 0 } else { ERR_CACHE_OPERATION_NOT_SUPPORTED });
        }
        if end > self.max_end && operation == WRITE {
            return reject(ERR_CACHE_OPERATION_NOT_SUPPORTED);
        }
        if !has_buffer && (operation == READ || operation == WRITE) {
            return reject(0);
        }

        let len = (end.min(self.max_end) - offset) as i32;
        let c = &mut self.cursor;
        c.operation = operation;
        c.offset = offset;
        c.remaining = len;
        c.result = 0;
        c.pending = false;
        c.finished = false;
        c.aborted = false;
        ffi::Admission { started: true, result: 0, len }
    }

    fn clear_range(&mut self) {
        self.cursor.range_found = false;
    }

    fn cancel(&mut self) {
        self.cursor.aborted |= self.cursor.operation != IDLE;
    }

    fn take_abort(&mut self) -> bool {
        std::mem::take(&mut self.cursor.aborted)
    }

    fn finish(&mut self) -> i32 {
        self.cursor.pending = false;
        self.cursor.operation = IDLE;
        self.cursor.result
    }

    fn begin_child(&mut self) -> bool {
        self.cursor.finished = true;
        self.cursor.remaining != 0 && self.cursor.result >= 0
    }

    fn verify_child(&mut self, words: &[u32], last_block: i32, last_len: i32) -> bool {
        let c = &mut self.cursor;
        c.child_offset = (c.offset % i64::from(self.child_size)) as i32;
        c.child_len = c.remaining.min(self.child_size - c.child_offset);
        if c.operation != READ {
            return true;
        }
        let first = c.child_offset / self.block_size;
        let stop = (c.child_offset + c.child_len + self.block_size - 1) / self.block_size;
        let hole = next_bit(words, first, stop, false);
        if hole == stop {
            return true;
        }
        let partial = if hole == last_block { last_len } else { 0 };
        if hole == first && partial <= c.child_offset % self.block_size {
            return false;
        }
        c.child_len = (hole * self.block_size - c.child_offset + partial).min(c.remaining);
        c.remaining = c.child_len;
        true
    }

    fn submitted_child(&mut self) {
        self.cursor.finished = false;
    }

    fn pend_child(&mut self) -> bool {
        !std::mem::replace(&mut self.cursor.pending, true)
    }

    fn advance(&mut self, count: i32) -> bool {
        let c = &mut self.cursor;
        if count < 0 {
            c.result = count;
            return false;
        }
        c.result += count;
        c.offset += i64::from(count);
        c.remaining -= count;
        c.remaining != 0
    }

    fn allocation(
        &self,
        count: i32,
        words: &[u32],
        partial_block: i32,
        partial_len: i32,
    ) -> ffi::Allocation {
        let skip = ffi::Allocation { update: false, first: 0, last: 0, partial_block, partial_len };
        if count <= 0 || self.cursor.operation != WRITE {
            return skip;
        }
        let offset = self.cursor.child_offset;
        let mut first = offset / self.block_size;
        let head = offset % self.block_size;
        if head != 0 && (partial_block != first || partial_len < head) {
            first += 1;
        }
        let last = (offset + count) / self.block_size;
        let tail = (offset + count) % self.block_size;
        if first > last {
            return skip;
        }
        let (partial_block, partial_len) =
            if tail != 0 && !bit(words, last) { (last, tail) } else { (-1, partial_len) };
        ffi::Allocation { update: true, first, last, partial_block, partial_len }
    }

    fn available_range(&mut self, words: &[u32], partial_block: i32, partial_len: i32) -> i32 {
        let c = &mut self.cursor;
        let window_start = i64::from(c.child_offset);
        let window_end = window_start + i64::from(c.child_len);
        let block = i64::from(self.block_size);
        let first = c.child_offset / self.block_size;
        let limit = (c.child_offset + c.child_len + self.block_size - 1) / self.block_size;
        let found = next_bit(words, first, limit, true);
        let stop = next_bit(words, found, limit, false);
        let mut start = i64::from(found) * block;
        let mut end = i64::from(stop) * block;
        let mut tail_start = i64::from(partial_block) * block;
        let mut tail_end = tail_start + i64::from(partial_len);
        if partial_block < 0 {
            tail_end = tail_start;
        }
        if start < end && tail_start < tail_end && end == tail_start {
            end = tail_end;
            tail_end = tail_start;
        }
        start = start.max(window_start);
        end = end.min(window_end);
        tail_start = tail_start.max(window_start);
        tail_end = tail_end.min(window_end);
        if start >= end || (tail_start < tail_end && tail_start < start) {
            (start, end) = (tail_start, tail_end);
        }
        if start >= end {
            return c.child_len;
        }

        c.range_found = true;
        c.offset += start - window_start;
        c.result = (end - start) as i32;
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_clips_at_supported_limit_but_write_rejects_crossing() {
        let mut state = new_sparse_state(64 * 1024, 4096, 1024);
        assert!(state.start(READ, 65535, 100, true).started);
        assert_eq!(state.cursor().remaining, 1);
        assert!(!state.start(WRITE, 0, 100, true).started);
        state.finish();
        assert_eq!(state.start(WRITE, 65535, 100, true).result, ERR_CACHE_OPERATION_NOT_SUPPORTED);
        assert_eq!(state.start(WRITE, i64::MAX, 1, true).result, ERR_INVALID_ARGUMENT);
    }

    #[test]
    fn joins_adjacent_partial_tail_and_stops_before_hole() {
        let mut state = new_sparse_state(64 * 1024, 4096, 1024);
        state.start(RANGE, 600, 3000, false);
        assert!(state.verify_child(&[1], 1, 128));
        assert_eq!(state.available_range(&[1], 1, 128), 0);
        assert_eq!(state.cursor().offset, 600);
        assert_eq!(state.finish(), 552);
        state.start(READ, 600, 3000, true);
        assert!(state.verify_child(&[1], 1, 128));
        assert_eq!(state.cursor().child_len, 552);
    }

    #[test]
    fn cancellation_and_pending_preserve_completed_prefix() {
        let mut state = new_sparse_state(64 * 1024, 4096, 1024);
        state.start(WRITE, 4090, 20, true);
        assert!(state.pend_child());
        assert!(!state.pend_child());
        state.cancel();
        assert!(state.advance(6));
        assert!(state.take_abort());
        assert_eq!(state.finish(), 6);
        assert_eq!(state.cursor().operation, IDLE);
    }
}
