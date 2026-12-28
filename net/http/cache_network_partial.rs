// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! The cursor joining cached and network byte ranges. HTTP header objects
//! and sparse disk requests stay native and consume committed decisions.

use crate::errors::ERR_IO_PENDING;

#[cxx::bridge(namespace = "net::cache_partial")]
mod ffi {
    struct RangeView {
        start: i64,
        size: i64,
        sparse: bool,
        truncated: bool,
        initial: bool,
        requested: bool,
        present: bool,
        final_range: bool,
    }

    struct ServerRange {
        acceptable: bool,
        set_first: bool,
        set_last: bool,
    }

    extern "Rust" {
        type PartialRange;
        fn new_partial_range() -> Box<PartialRange>;
        fn view(self: &PartialRange) -> RangeView;
        fn request(self: &mut PartialRange, present: bool);
        fn set_start(self: &mut PartialRange, start: i64);
        fn clear_size(self: &mut PartialRange);
        fn stored_body(self: &mut PartialRange, sparse: bool, size: i64);
        fn truncated_body(self: &mut PartialRange, size: i64, current_len: i32);
        fn restart_full_body(self: &mut PartialRange);
        fn normalize_start(self: &mut PartialRange) -> bool;
        fn next_len(self: &PartialRange, has_end: bool, end: i64) -> i32;
        fn probe(
            self: &mut PartialRange,
            error: i32,
            len: i32,
            start: i64,
            asynchronous: bool,
        ) -> i32;
        fn derive_cached_range(
            self: &mut PartialRange,
            length: i32,
            has_first: bool,
            first: i64,
        ) -> i32;
        fn prepare(self: &mut PartialRange, len: i32, has_end: bool) -> i64;
        fn validate_not_modified(self: &PartialRange, valid: bool, bounded: bool) -> bool;
        fn validate_server_range(
            self: &mut PartialRange,
            start: i64,
            end: i64,
            total: i64,
            content_length: u64,
            has_first: bool,
            has_last: bool,
            requested_end: i64,
        ) -> ServerRange;
        fn read_len(self: &PartialRange, wanted: i32) -> i32;
        fn is_network_read_ok(self: &PartialRange, len: i32) -> bool;
        fn advance(self: &mut PartialRange, result: i32, cached: bool);
    }
}

pub struct PartialRange {
    view: ffi::RangeView,
    end: i64,
    cached_start: i64,
    cached_len: i32,
}

fn new_partial_range() -> Box<PartialRange> {
    Box::new(PartialRange {
        view: ffi::RangeView {
            start: 0,
            size: 0,
            sparse: true,
            truncated: false,
            initial: false,
            requested: false,
            present: false,
            final_range: false,
        },
        end: 0,
        cached_start: 0,
        cached_len: 0,
    })
}

impl PartialRange {
    fn view(&self) -> ffi::RangeView {
        ffi::RangeView {
            start: self.view.start,
            size: self.view.size,
            sparse: self.view.sparse,
            truncated: self.view.truncated,
            initial: self.view.initial,
            requested: self.view.requested,
            present: self.view.present,
            final_range: self.view.final_range,
        }
    }

    fn request(&mut self, present: bool) {
        self.view.requested = present;
    }
    fn set_start(&mut self, start: i64) {
        self.view.start = start;
    }
    fn clear_size(&mut self) {
        self.view.size = 0;
    }

    fn stored_body(&mut self, sparse: bool, size: i64) {
        self.view.sparse = sparse;
        self.view.size = size;
    }

    fn truncated_body(&mut self, size: i64, current_len: i32) {
        self.view.truncated = true;
        self.view.initial = true;
        self.view.sparse = false;
        self.view.size = size;
        self.view.start = i64::from(current_len);
        self.cached_len = current_len;
        self.cached_start = i64::from(current_len) + 1;
    }

    fn restart_full_body(&mut self) {
        self.view.start = 0;
        self.cached_start = 0;
        self.view.initial = false;
    }

    fn normalize_start(&mut self) -> bool {
        let valid = self.view.start >= 0;
        self.view.start = self.view.start.max(0);
        valid
    }

    fn next_len(&self, has_end: bool, end: i64) -> i32 {
        if self.view.size == 0 {
            0
        } else if has_end {
            end.wrapping_sub(self.view.start).wrapping_add(1).min(i64::from(i32::MAX)) as i32
        } else {
            i32::MAX
        }
    }

    fn probe(&mut self, error: i32, len: i32, start: i64, asynchronous: bool) -> i32 {
        self.cached_len = if error == 0 { len } else { error };
        if asynchronous || self.cached_len != ERR_IO_PENDING {
            self.cached_start = start;
        }
        self.validation_result()
    }

    fn validation_result(&self) -> i32 {
        if self.cached_len < 0 {
            self.cached_len
        } else {
            1
        }
    }

    fn derive_cached_range(&mut self, length: i32, has_first: bool, first: i64) -> i32 {
        if !self.view.truncated {
            self.cached_len = if has_first && first >= self.view.size { 0 } else { length };
            self.cached_start = self.view.start;
        }
        self.validation_result()
    }

    fn prepare(&mut self, len: i32, has_end: bool) -> i64 {
        self.view.present = false;
        if self.cached_len == 0 {
            self.view.final_range = true;
            self.cached_start =
                if has_end { self.view.start.wrapping_add(i64::from(len)) } else { 0 };
        }

        self.end = if self.view.start == self.cached_start {
            self.view.present = true;
            self.view.final_range |= len == self.cached_len;
            self.cached_start.wrapping_add(i64::from(self.cached_len)).wrapping_sub(1)
        } else {
            self.cached_start.wrapping_sub(1)
        };
        self.end
    }

    fn validate_not_modified(&self, valid: bool, bounded: bool) -> bool {
        !valid || self.view.truncated || bounded
    }

    fn validate_server_range(
        &mut self,
        start: i64,
        end: i64,
        total: i64,
        content_length: u64,
        has_first: bool,
        has_last: bool,
        requested_end: i64,
    ) -> ffi::ServerRange {
        let mut result = ffi::ServerRange { acceptable: false, set_first: false, set_last: false };
        if total <= 0 || (content_length > 0 && content_length != (end - start + 1) as u64) {
            return result;
        }

        if self.view.size == 0 {
            self.view.size = total;
            if !has_first {
                result.set_first = true;
                self.view.start = start;
            }
            result.set_last = !has_last;
        } else if self.view.size != total {
            return result;
        }

        result.set_last |= self.view.truncated && !has_last;
        if start != self.view.start {
            return result;
        }

        if self.end == 0 {
            debug_assert!(has_last || result.set_last);
            self.end = if result.set_last { end } else { requested_end };
            if self.end >= self.view.size {
                self.end = end;
                result.set_last = true;
            }
        }
        result.acceptable = end == self.end;
        result
    }

    fn read_len(&self, wanted: i32) -> i32 {
        wanted.min(self.cached_len)
    }

    fn is_network_read_ok(&self, len: i32) -> bool {
        len == 0
            || self.view.start.checked_add(i64::from(len) - 1).is_some_and(|end| end <= self.end)
    }

    fn advance(&mut self, result: i32, cached: bool) {
        if result > 0 {
            self.view.start = self.view.start.wrapping_add(i64::from(result));
            if cached {
                self.cached_len -= result;
                debug_assert!(self.cached_len >= 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_entry_probes_one_new_byte_and_then_replays_cached_prefix() {
        let mut range = new_partial_range();
        range.truncated_body(100, 40);
        assert!(range.view().initial);
        assert_eq!(range.derive_cached_range(60, true, 40), 1);
        assert_eq!(range.prepare(60, true), 40);
        assert!(!range.view().present);
        assert!(range.validate_server_range(40, 40, 100, 1, true, true, 99).acceptable);
        range.restart_full_body();
        assert_eq!(range.prepare(100, true), 39);
        assert!(range.view().present);
        assert!(!range.view().initial);
        range.advance(40, true);
        assert_eq!(range.view().start, 40);
        assert_eq!(range.prepare(60, true), 99);
        assert!(range.view().final_range);
        assert!(!range.view().present);
    }

    #[test]
    fn sparse_probe_can_be_pending_then_finish_with_no_cached_bytes() {
        let mut range = new_partial_range();
        range.stored_body(true, 100);
        range.set_start(20);
        assert_eq!(range.probe(ERR_IO_PENDING, 0, 0, false), ERR_IO_PENDING);
        assert_eq!(range.probe(0, 0, 0, true), 1);
        assert_eq!(range.prepare(80, true), 99);
        assert!(range.is_network_read_ok(80));
        assert!(!range.is_network_read_ok(81));
    }

    #[test]
    fn first_response_can_resolve_suffix_and_reduce_out_of_bounds_end() {
        let mut suffix = new_partial_range();
        let response = suffix.validate_server_range(5, 9, 10, 5, false, false, -1);
        assert!(response.acceptable && response.set_first && response.set_last);
        let mut bounded = new_partial_range();
        let response = bounded.validate_server_range(0, 9, 10, 10, true, true, 30);
        assert!(response.acceptable && !response.set_first && response.set_last);
        assert!(!bounded.validate_server_range(0, 9, 11, 10, true, true, 9).acceptable);
    }
}
