// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Shared writer bookkeeping. All callbacks and compressor effects occur
//! after the Rust state transition returns.

#[cxx::bridge(namespace = "net::cache_writers")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum FinalAction {
        Failed,
        Cancelled,
        Exhausted,
        Continue,
        Metadata,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum EofAction {
        Truncated,
        Finalize,
        Complete,
    }

    extern "Rust" {
        type WriterState;
        fn new_writer_state(max_finalize_rounds: i32) -> Box<WriterState>;
        fn state(self: &WriterState) -> u8;
        fn set_state(self: &mut WriterState, next: u8);
        fn take_state(self: &mut WriterState) -> u8;
        fn network_only(self: &WriterState) -> bool;
        fn set_network_only(self: &mut WriterState);
        fn compressing(self: &WriterState) -> bool;
        fn set_compressing(self: &mut WriterState, enabled: bool);
        fn begin_body_write(self: &mut WriterState, count: i32) -> bool;
        fn body_count(self: &WriterState) -> i32;
        fn set_compressed_count(self: &mut WriterState, count: i32);
        fn compressed_count(self: &WriterState) -> i32;
        fn body_write_matches(self: &WriterState, result: i32) -> bool;
        fn body_eof(
            self: &WriterState,
            has_length: bool,
            expected: i64,
            received: i64,
        ) -> EofAction;
        fn begin_finalize(self: &mut WriterState, remaining: i32, written: i32) -> bool;
        fn finalize_result(self: &mut WriterState, result: i32, compressor: bool) -> FinalAction;
    }
}

pub struct WriterState {
    next: u8,
    network_only: bool,
    compressing: bool,
    body_count: i32,
    compressed_count: i32,
    finalize_remaining: i32,
    finalize_rounds: i32,
    max_finalize_rounds: i32,
}

fn new_writer_state(max_finalize_rounds: i32) -> Box<WriterState> {
    Box::new(WriterState {
        next: 1,
        network_only: false,
        compressing: false,
        body_count: 0,
        compressed_count: 0,
        finalize_remaining: 0,
        finalize_rounds: 0,
        max_finalize_rounds,
    })
}

impl WriterState {
    fn state(&self) -> u8 {
        self.next
    }
    fn set_state(&mut self, next: u8) {
        self.next = next;
    }
    fn take_state(&mut self) -> u8 {
        std::mem::replace(&mut self.next, 0)
    }
    fn network_only(&self) -> bool {
        self.network_only
    }
    fn set_network_only(&mut self) {
        self.network_only = true;
    }
    fn compressing(&self) -> bool {
        self.compressing
    }
    fn set_compressing(&mut self, enabled: bool) {
        self.compressing = enabled;
    }

    fn begin_body_write(&mut self, count: i32) -> bool {
        self.body_count = count;
        let skip = count == 0 || self.network_only;
        if skip && self.compressing {
            self.compressed_count = 0;
        }
        !skip
    }

    fn body_count(&self) -> i32 {
        self.body_count
    }
    fn set_compressed_count(&mut self, count: i32) {
        self.compressed_count = count;
    }
    fn compressed_count(&self) -> i32 {
        self.compressed_count
    }

    fn body_write_matches(&self, result: i32) -> bool {
        result == if self.compressing { self.compressed_count } else { self.body_count }
    }

    fn body_eof(&self, has_length: bool, expected: i64, received: i64) -> ffi::EofAction {
        if has_length && expected > received {
            ffi::EofAction::Truncated
        } else if self.compressing {
            ffi::EofAction::Finalize
        } else {
            ffi::EofAction::Complete
        }
    }

    fn begin_finalize(&mut self, remaining: i32, written: i32) -> bool {
        self.finalize_remaining = remaining;
        self.compressed_count = written;
        written != 0 || remaining != 0
    }

    fn finalize_result(&mut self, result: i32, compressor: bool) -> ffi::FinalAction {
        if result != self.compressed_count {
            ffi::FinalAction::Failed
        } else if !compressor {
            ffi::FinalAction::Cancelled
        } else if self.finalize_remaining > 0 {
            self.finalize_rounds += 1;
            if self.finalize_rounds > self.max_finalize_rounds {
                ffi::FinalAction::Exhausted
            } else {
                ffi::FinalAction::Continue
            }
        } else {
            ffi::FinalAction::Metadata
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffi::{EofAction, FinalAction};

    #[test]
    fn writer_matches_disk_result_without_confusing_wire_and_compressed_counts() {
        let mut writer = new_writer_state(2);
        writer.set_compressing(true);
        assert!(writer.begin_body_write(40));
        writer.set_compressed_count(7);
        assert!(writer.body_write_matches(7));
        assert!(!writer.body_write_matches(40));
        assert_eq!(writer.body_count(), 40);
        assert_eq!(writer.body_eof(true, 40, 7), EofAction::Truncated);
        assert_eq!(writer.body_eof(true, 40, 40), EofAction::Finalize);
        assert!(!writer.begin_body_write(0));
        assert!(writer.body_write_matches(0));
    }

    #[test]
    fn finish_orders_eof_flush_budget_and_cache_only_failures() {
        let mut writer = new_writer_state(1);
        assert!(writer.begin_finalize(2, 8));
        assert_eq!(writer.finalize_result(7, false), FinalAction::Failed);
        assert_eq!(writer.finalize_result(8, false), FinalAction::Cancelled);
        assert_eq!(writer.finalize_result(8, true), FinalAction::Continue);
        assert_eq!(writer.finalize_result(8, true), FinalAction::Exhausted);
        assert!(!writer.begin_finalize(0, 0));
        assert_eq!(writer.finalize_result(0, true), FinalAction::Metadata);
    }
}
