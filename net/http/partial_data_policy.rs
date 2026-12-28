// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[path = "http_byte_range_rust_core.rs"]
mod byte_range;

use byte_range::State as ByteRange;

#[cxx::bridge(namespace = "net::partial_data_policy")]
mod ffi {
    enum StoredSizeSource {
        Reject,
        Truncated,
        ContentLength,
        CacheSize,
    }

    enum StoredSizeResult {
        Reject,
        Resume,
        CheckSparse,
        Complete,
    }

    struct ValidationPlan {
        scan_sparse: bool,
        offset: i64,
        length: i32,
        result: i32,
    }

    struct RequestHeadersPlan {
        use_extra_headers: bool,
        range: String,
    }

    enum ResponseAction {
        Keep,
        Reject,
        SetRange,
        SetFullLength,
    }

    struct ResponseHeadersPlan {
        action: ResponseAction,
        size: i64,
        first: i64,
        last: i64,
        suffix: i64,
        replace_range_status: bool,
    }

    enum CacheIoAction {
        Empty,
        InvalidOffset,
        Sparse,
        Regular,
    }

    struct CacheIoPlan {
        action: CacheIoAction,
        offset: i64,
        length: i32,
    }

    extern "Rust" {
        type Policy;

        fn new_policy() -> Box<Policy>;
        fn reject_request_range(self: &mut Policy, has_range: bool);
        fn set_user_range(self: &mut Policy, first: i64, last: i64, suffix: i64) -> bool;
        fn restored_range(self: &Policy) -> String;
        fn plan_validation(self: &mut Policy) -> ValidationPlan;
        fn record_available_range(
            self: &mut Policy,
            start: i64,
            available_len: i32,
            net_error: i32,
            pending_error: i32,
            completed: bool,
        ) -> i32;
        fn prepare_validation(self: &mut Policy) -> RequestHeadersPlan;
        fn is_current_range_cached(self: &Policy) -> bool;
        fn is_last_range(self: &Policy) -> bool;
        fn begin_stored_update(
            self: &mut Policy,
            truncated: bool,
            partial_content: bool,
            writing_in_progress: bool,
        ) -> StoredSizeSource;
        fn record_stored_size(
            self: &mut Policy,
            source: StoredSizeSource,
            size: i64,
        ) -> StoredSizeResult;
        fn start_truncated_probe(self: &mut Policy, size: i64, cache_size: i64);
        fn restart_truncated_download(self: &mut Policy);
        fn resolve_requested_range(self: &mut Policy) -> bool;
        fn accepts_not_modified(self: &Policy) -> bool;
        fn accept_content_range(
            self: &mut Policy,
            start: i64,
            end: i64,
            total: i64,
            content_length: i64,
        ) -> bool;
        fn plan_response(self: &Policy, success: bool) -> ResponseHeadersPlan;
        fn resource_size(self: &Policy) -> i64;
        fn plan_cache_io(self: &Policy, length: i32, reading: bool) -> CacheIoPlan;
        fn is_network_read_ok(self: &Policy, length: i32) -> bool;
        fn complete_read(self: &mut Policy, result: i32, from_cache: bool);
        fn initial_validation(self: &Policy) -> bool;
        fn range_requested(self: &Policy) -> bool;
    }
}

use ffi::{
    CacheIoAction, CacheIoPlan, RequestHeadersPlan, ResponseAction, ResponseHeadersPlan,
    StoredSizeResult, StoredSizeSource, ValidationPlan,
};

pub struct Policy {
    current_start: i64,
    current_end: i64, // Inclusive.
    cached_start: i64,
    cached_min_len: i32, // Unread cached bytes, or a latched network error.
    resource_size: i64,
    user_range: ByteRange,
    byte_range: ByteRange,
    range_requested: bool,
    range_present: bool,
    final_range: bool,
    sparse_entry: bool,
    truncated: bool,
    initial_validation: bool,
}

fn new_policy() -> Box<Policy> {
    Box::new(Policy {
        current_start: 0,
        current_end: 0,
        cached_start: 0,
        cached_min_len: 0,
        resource_size: 0,
        user_range: ByteRange::new(),
        byte_range: ByteRange::new(),
        range_requested: false,
        range_present: false,
        final_range: false,
        sparse_entry: true,
        truncated: false,
        initial_validation: false,
    })
}

fn range_header(range: ByteRange) -> String {
    debug_assert!(range.is_valid());
    debug_assert!(range.is_suffix() || range.has_first());
    let header = range.header();
    std::str::from_utf8(header.as_bytes()).expect("byte range headers are ASCII").to_owned()
}

fn validation_result(length_or_error: i32) -> i32 {
    // Zero from a range scan still allows fetching more bytes from the network.
    if length_or_error < 0 {
        length_or_error
    } else {
        1
    }
}

impl Policy {
    fn reject_request_range(&mut self, has_range: bool) {
        self.range_requested = has_range;
    }

    fn set_user_range(&mut self, first: i64, last: i64, suffix: i64) -> bool {
        self.range_requested = true;
        self.byte_range = ByteRange { first, last, suffix, computed: false };
        self.user_range = self.byte_range;
        if !self.byte_range.is_valid() {
            return false;
        }
        self.current_start = self.byte_range.first;
        true
    }

    fn restored_range(&self) -> String {
        debug_assert!(self.current_start >= 0 || self.byte_range.is_suffix());
        if self.truncated || !self.byte_range.is_valid() {
            return String::new();
        }

        let end =
            if self.byte_range.is_suffix() { self.byte_range.suffix } else { self.byte_range.last };
        range_header(if self.current_start < 0 {
            ByteRange::suffix(end)
        } else {
            ByteRange::bounded(self.current_start, end)
        })
    }

    fn next_range_len(&self) -> i32 {
        if self.resource_size == 0 {
            return 0;
        }
        if !self.byte_range.has_last() {
            return i32::MAX;
        }
        let length = i128::from(self.byte_range.last) - i128::from(self.current_start) + 1;
        length.min(i128::from(i32::MAX)) as i32
    }

    fn plan_validation(&mut self) -> ValidationPlan {
        debug_assert!(self.current_start >= 0);
        let mut length = self.next_range_len();
        let mut plan =
            ValidationPlan { scan_sparse: false, offset: self.current_start, length, result: 0 };
        if length == 0 {
            return plan;
        }

        if self.sparse_entry {
            plan.scan_sparse = true;
        } else {
            if !self.truncated {
                // Be consistent if the caller reached this point despite an unsatisfiable range.
                if self.byte_range.has_first() && self.byte_range.first >= self.resource_size {
                    length = 0;
                }
                self.cached_min_len = length;
                self.cached_start = self.current_start;
            }
            plan.result = validation_result(self.cached_min_len);
        }
        plan
    }

    fn record_available_range(
        &mut self,
        start: i64,
        available_len: i32,
        net_error: i32,
        pending_error: i32,
        completed: bool,
    ) -> i32 {
        // net::OK is zero. A pending synchronous result leaves the cached offset alone.
        self.cached_min_len = if net_error == 0 { available_len } else { net_error };
        if completed || self.cached_min_len != pending_error {
            self.cached_start = start;
        }
        validation_result(self.cached_min_len)
    }

    fn prepare_validation(&mut self) -> RequestHeadersPlan {
        debug_assert!(self.current_start >= 0);
        debug_assert!(self.cached_min_len >= 0);
        let length = self.next_range_len();
        if length == 0 {
            // An empty stored body uses the original user range and existing headers.
            return RequestHeadersPlan {
                use_extra_headers: false,
                range: range_header(self.user_range),
            };
        }

        self.range_present = false;
        if self.cached_min_len == 0 {
            self.final_range = true;
            self.cached_start = if self.byte_range.has_last() {
                self.current_start.wrapping_add(i64::from(length))
            } else {
                0
            };
        }

        if self.current_start == self.cached_start {
            self.range_present = true;
            self.current_end = self.cached_start.wrapping_add(i64::from(self.cached_min_len) - 1);
            if length == self.cached_min_len {
                self.final_range = true;
            }
        } else {
            self.current_end = self.cached_start.wrapping_sub(1);
        }

        RequestHeadersPlan {
            use_extra_headers: true,
            range: range_header(ByteRange::bounded(self.current_start, self.current_end)),
        }
    }

    fn is_current_range_cached(&self) -> bool {
        self.range_present
    }

    fn is_last_range(&self) -> bool {
        self.final_range
    }

    fn begin_stored_update(
        &mut self,
        truncated: bool,
        partial_content: bool,
        writing_in_progress: bool,
    ) -> StoredSizeSource {
        self.resource_size = 0;
        if truncated {
            if self.byte_range.is_valid() {
                return StoredSizeSource::Reject;
            }
            return StoredSizeSource::Truncated;
        }

        self.sparse_entry = partial_content;
        if writing_in_progress || self.sparse_entry {
            // A writer may have stored only part of the body. A sparse 206 stores
            // the full resource length in Content-Length and keeps its body elsewhere.
            StoredSizeSource::ContentLength
        } else {
            StoredSizeSource::CacheSize
        }
    }

    fn record_stored_size(&mut self, source: StoredSizeSource, size: i64) -> StoredSizeResult {
        if source == StoredSizeSource::Truncated {
            if size <= 0 {
                return StoredSizeResult::Reject;
            }
            self.truncated = true;
            self.initial_validation = true;
            self.sparse_entry = false;
            return StoredSizeResult::Resume;
        }

        self.resource_size = size;
        if source == StoredSizeSource::ContentLength && size <= 0 {
            StoredSizeResult::Reject
        } else if self.sparse_entry {
            StoredSizeResult::CheckSparse
        } else {
            StoredSizeResult::Complete
        }
    }

    fn start_truncated_probe(&mut self, size: i64, cache_size: i64) {
        // The native probe narrowed the stream size to int before using it.
        let current_len = cache_size as i32;
        self.byte_range.first = i64::from(current_len);
        self.resource_size = size;
        self.current_start = i64::from(current_len);
        self.cached_min_len = current_len;
        // A one-byte gap makes validation probe for resumption with If-Range.
        self.cached_start = i64::from(current_len.wrapping_add(1));
    }

    fn restart_truncated_download(&mut self) {
        debug_assert!(self.truncated);
        debug_assert!(!self.sparse_entry);
        self.current_start = 0;
        self.cached_start = 0;
        self.initial_validation = false;
    }

    fn resolve_requested_range(&mut self) -> bool {
        if self.byte_range.is_valid() {
            if !self.byte_range.compute_bounds(self.resource_size) {
                return false;
            }
            if self.truncated {
                return true;
            }
            if self.current_start < 0 {
                self.current_start = self.byte_range.first;
            }
        } else {
            self.current_start = 0;
            self.byte_range.last = self.resource_size.wrapping_sub(1);
        }

        if self.current_start < 0 {
            self.current_start = 0;
            return false;
        }
        true
    }

    fn accepts_not_modified(&self) -> bool {
        !self.byte_range.is_valid()
            || self.truncated
            || (self.byte_range.has_first() && self.byte_range.has_last())
    }

    fn accept_content_range(
        &mut self,
        start: i64,
        end: i64,
        total: i64,
        content_length: i64,
    ) -> bool {
        if start < 0 || end < start || total <= end {
            return false;
        }
        // Some servers omit the length on a 206. Preserve the existing tolerance
        // for missing and zero Content-Length values.
        if content_length > 0 && content_length != end - start + 1 {
            return false;
        }

        if self.resource_size == 0 {
            self.resource_size = total;
            if !self.byte_range.has_first() {
                self.byte_range.first = start;
                self.current_start = start;
            }
            if !self.byte_range.has_last() {
                self.byte_range.last = end;
            }
        } else if self.resource_size != total {
            return false;
        }

        if self.truncated && !self.byte_range.has_last() {
            self.byte_range.last = end;
        }
        if start != self.current_start {
            return false;
        }

        if self.current_end == 0 {
            debug_assert!(self.byte_range.has_last());
            self.current_end = self.byte_range.last;
            if self.current_end >= self.resource_size {
                self.current_end = end;
                self.byte_range.last = end;
            }
        }
        end == self.current_end
    }

    fn plan_response(&self, success: bool) -> ResponseHeadersPlan {
        let (action, replace_range_status) = if self.truncated {
            (ResponseAction::Keep, false)
        } else if !success {
            (ResponseAction::Reject, false)
        } else if self.byte_range.is_valid() && self.resource_size != 0 {
            (ResponseAction::SetRange, !self.sparse_entry)
        } else {
            (ResponseAction::SetFullLength, false)
        };
        ResponseHeadersPlan {
            action,
            size: self.resource_size,
            first: self.byte_range.first,
            last: self.byte_range.last,
            suffix: self.byte_range.suffix,
            replace_range_status,
        }
    }

    fn resource_size(&self) -> i64 {
        self.resource_size
    }

    fn plan_cache_io(&self, length: i32, reading: bool) -> CacheIoPlan {
        let length = if reading { length.min(self.cached_min_len) } else { length };
        if reading && length == 0 {
            return CacheIoPlan { action: CacheIoAction::Empty, offset: 0, length };
        }

        let (action, offset) = if self.sparse_entry {
            (CacheIoAction::Sparse, self.current_start)
        } else if self.current_start > i64::from(i32::MAX) {
            (CacheIoAction::InvalidOffset, 0)
        } else {
            (CacheIoAction::Regular, i64::from(self.current_start as i32))
        };
        CacheIoPlan { action, offset, length }
    }

    fn is_network_read_ok(&self, length: i32) -> bool {
        length == 0
            || self
                .current_start
                .checked_add(i64::from(length) - 1)
                .is_some_and(|end| end <= self.current_end)
    }

    fn complete_read(&mut self, result: i32, from_cache: bool) {
        if result <= 0 {
            return;
        }

        self.current_start = self.current_start.wrapping_add(i64::from(result));
        if from_cache {
            self.cached_min_len = self.cached_min_len.wrapping_sub(result);
            debug_assert!(self.cached_min_len >= 0);
        }
    }

    fn initial_validation(&self) -> bool {
        self.initial_validation
    }

    fn range_requested(&self) -> bool {
        self.range_requested
    }
}
