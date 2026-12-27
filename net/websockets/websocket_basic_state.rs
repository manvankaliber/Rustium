// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// State for the basic stream. C++ retains time arithmetic, NetLog, masking,
// frame payloads, socket ownership, and callback lifetimes.
#[cxx::bridge(namespace = "net::websocket_basic")]
mod ffi {
    struct Sample {
        ready: bool,
        start_ticks: i64,
        byte_total: i32,
        pending_reads: usize,
        completed_reads: usize,
        window: usize,
    }

    struct BatchResult {
        frame_size: u64,
        remaining: u64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ReadResult {
        Error,
        Eof,
        Data,
    }

    extern "Rust" {
        type BufferManager;
        fn new_buffer_manager() -> Box<BufferManager>;
        fn on_read(self: &mut BufferManager, start_ticks: i64);
        fn on_complete(self: &mut BufferManager, size: i32) -> Sample;
        fn set_window(self: &mut BufferManager, size: usize);
        fn set_large(self: &mut BufferManager, large: bool);
        fn is_large(self: &BufferManager) -> bool;

        type WriteBatch;
        fn new_write_batch() -> Box<WriteBatch>;
        fn add_frame(self: &mut WriteBatch, payload_size: u64, header_size: u64) -> BatchResult;
        fn serialized_size(self: &WriteBatch) -> i32;
        fn record_opcode(self: &mut WriteBatch, opcode: i32);
        fn final_write(self: &WriteBatch) -> bool;
        fn read_result(result: i32) -> ReadResult;
    }
}

use std::collections::VecDeque;
use ffi::{BatchResult, ReadResult, Sample};

pub struct BufferManager {
    large: bool,
    window: usize,
    starts: VecDeque<i64>,
    sizes: VecDeque<i32>,
    total: i32,
}

fn new_buffer_manager() -> Box<BufferManager> {
    Box::new(BufferManager {
        large: false,
        window: 100,
        starts: VecDeque::new(),
        sizes: VecDeque::new(),
        total: 0,
    })
}

impl BufferManager {
    fn on_read(&mut self, start_ticks: i64) {
        self.starts.push_back(start_ticks);
    }
    fn on_complete(&mut self, size: i32) -> Sample {
        self.total = self.total.wrapping_add(size);
        self.sizes.push_back(size);
        let pending_reads = self.starts.len();
        let mut sample = Sample {
            ready: false,
            start_ticks: 0,
            byte_total: 0,
            pending_reads,
            completed_reads: self.sizes.len(),
            window: self.window,
        };
        if pending_reads == self.window {
            sample.ready = true;
            sample.start_ticks = self.starts.pop_front().expect("full read window");
            sample.byte_total = self.total;
            self.total = self.total.wrapping_sub(self.sizes.pop_front().expect("full size window"));
        }
        sample
    }
    fn set_window(&mut self, size: usize) {
        self.window = size;
    }
    fn set_large(&mut self, large: bool) {
        self.large = large;
    }
    fn is_large(&self) -> bool {
        self.large
    }
}

pub struct WriteBatch {
    total: u64,
    final_write: bool,
}
fn new_write_batch() -> Box<WriteBatch> {
    Box::new(WriteBatch { total: 0, final_write: false })
}
impl WriteBatch {
    fn add_frame(&mut self, payload_size: u64, header_size: u64) -> BatchResult {
        // Match native unsigned addition and CHECK_LE against INT_MAX.
        let frame_size = payload_size.wrapping_add(header_size);
        let remaining = i32::MAX as u64 - self.total;
        if frame_size <= remaining {
            self.total += frame_size;
        }
        BatchResult { frame_size, remaining }
    }
    fn serialized_size(&self) -> i32 {
        self.total as i32
    }
    fn record_opcode(&mut self, opcode: i32) {
        self.final_write |= opcode == 8;
    }
    fn final_write(&self) -> bool {
        self.final_write
    }
}

fn read_result(result: i32) -> ReadResult {
    if result < 0 {
        ReadResult::Error
    } else if result == 0 {
        ReadResult::Eof
    } else {
        ReadResult::Data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_window_keeps_overlapping_samples() {
        let mut m = new_buffer_manager();
        m.set_window(2);
        m.on_read(10);
        assert!(!m.on_complete(3).ready);
        m.on_read(20);
        let a = m.on_complete(5);
        assert!(a.ready);
        assert_eq!((a.start_ticks, a.byte_total), (10, 8));
        m.on_read(30);
        let b = m.on_complete(7);
        assert_eq!((b.start_ticks, b.byte_total), (20, 12));
        m.set_large(true);
        assert!(m.is_large());
    }

    #[test]
    fn batch_sizes_and_close_detection() {
        let mut b = new_write_batch();
        let first = b.add_frame(10, 6);
        assert!(first.frame_size <= first.remaining);
        let second = b.add_frame(0, 6);
        assert!(second.frame_size <= second.remaining);
        assert_eq!(b.serialized_size(), 22);
        let too_large = b.add_frame(i32::MAX as u64, 6);
        assert!(too_large.frame_size > too_large.remaining);
        assert_eq!(b.serialized_size(), 22);
        b.record_opcode(2);
        assert!(!b.final_write());
        b.record_opcode(8);
        b.record_opcode(0);
        assert!(b.final_write());
        assert_eq!(read_result(-2), ReadResult::Error);
        assert_eq!(read_result(0), ReadResult::Eof);
        assert_eq!(read_result(1), ReadResult::Data);
    }
}
