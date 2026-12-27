// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! The state of one HTTP cache transaction. Adapters keep ownership of HTTP
//! requests, entries, callbacks and stream implementations.

#[cxx::bridge(namespace = "net::cache_transaction")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum ReadTarget {
        None,
        Network,
        Cache,
        Writer,
    }
    struct DeferredResult {
        present: bool,
        value: i32,
    }
    struct Access {
        success: bool,
        ordinary_read_write: bool,
    }

    extern "Rust" {
        type TransactionState;
        fn new_transaction_state() -> Box<TransactionState>;
        fn state(self: &TransactionState) -> u8;
        fn set_state(self: &mut TransactionState, next: u8);
        fn take_state(self: &mut TransactionState) -> u8;
        fn mode(self: &TransactionState) -> u8;
        fn set_mode(self: &mut TransactionState, mode: u8);
        fn configure_access(
            self: &mut TransactionState,
            cacheable: bool,
            cache_only: bool,
            bypass: bool,
            external_validation: bool,
            invalidates: bool,
            head: bool,
        ) -> Access;
        fn cache_pending(self: &TransactionState) -> bool;
        fn set_cache_pending(self: &mut TransactionState, pending: bool);
        fn waiting_for_cache(self: &TransactionState) -> bool;
        fn begin_parallel_cache_io(self: &mut TransactionState);
        fn end_parallel_cache_io(self: &mut TransactionState);
        fn defer_network_result(self: &mut TransactionState, result: i32);
        fn has_deferred_result(self: &TransactionState) -> bool;
        fn take_deferred_result(self: &mut TransactionState) -> DeferredResult;
        fn read_offset(self: &TransactionState) -> i32;
        fn advance_read(self: &mut TransactionState, result: i32);
        fn compressed_offset(self: &TransactionState) -> usize;
        fn advance_compressed(self: &mut TransactionState, consumed: usize);
        fn reset_compressed(self: &mut TransactionState);
        fn read_target(
            self: &TransactionState,
            entry: bool,
            network: bool,
            writer: bool,
            partial: bool,
            size: i32,
            network_only: bool,
            compressed: bool,
        ) -> ReadTarget;
        fn partial_read_finished(self: &TransactionState, truncated: bool, last: bool) -> bool;
    }
}

const UNSET: u8 = 0;
const NONE: u8 = 1;
const NO_ACCESS: u8 = 0;
const READ: u8 = 3;
const WRITE: u8 = 4;
const READ_WRITE: u8 = 7;
const UPDATE: u8 = 5;

pub struct TransactionState {
    next: u8,
    mode: u8,
    cache_pending: bool,
    parallel_cache: bool,
    deferred_result: Option<i32>,
    read_offset: i32,
    compressed_offset: usize,
}

fn new_transaction_state() -> Box<TransactionState> {
    Box::new(TransactionState {
        next: NONE,
        mode: NO_ACCESS,
        cache_pending: false,
        parallel_cache: false,
        deferred_result: None,
        read_offset: 0,
        compressed_offset: 0,
    })
}

impl TransactionState {
    fn state(&self) -> u8 {
        self.next
    }
    fn set_state(&mut self, next: u8) {
        self.next = next;
    }
    fn take_state(&mut self) -> u8 {
        std::mem::replace(&mut self.next, UNSET)
    }
    fn mode(&self) -> u8 {
        self.mode
    }
    fn set_mode(&mut self, mode: u8) {
        self.mode = mode;
    }

    fn configure_access(
        &mut self,
        cacheable: bool,
        cache_only: bool,
        bypass: bool,
        external_validation: bool,
        invalidates: bool,
        head: bool,
    ) -> ffi::Access {
        self.mode = NO_ACCESS;
        let mut ordinary_read_write = false;
        if cacheable {
            if cache_only && bypass {
                return ffi::Access { success: false, ordinary_read_write };
            }
            self.mode = if cache_only {
                READ
            } else if bypass {
                WRITE
            } else {
                ordinary_read_write = true;
                READ_WRITE
            };
            if external_validation {
                self.mode = if self.mode & WRITE != 0 { UPDATE } else { NO_ACCESS };
            }
        }
        if (invalidates && self.mode != READ_WRITE && self.mode != WRITE)
            || (head && self.mode == WRITE)
        {
            self.mode = NO_ACCESS;
        }
        ffi::Access { success: !cache_only || self.mode & READ != 0, ordinary_read_write }
    }

    fn cache_pending(&self) -> bool {
        self.cache_pending
    }
    fn set_cache_pending(&mut self, pending: bool) {
        self.cache_pending = pending;
    }
    fn waiting_for_cache(&self) -> bool {
        self.parallel_cache
    }
    fn begin_parallel_cache_io(&mut self) {
        self.parallel_cache = true;
    }
    fn end_parallel_cache_io(&mut self) {
        self.parallel_cache = false;
        self.cache_pending = false;
    }
    fn defer_network_result(&mut self, result: i32) {
        self.deferred_result = Some(result);
    }
    fn has_deferred_result(&self) -> bool {
        self.deferred_result.is_some()
    }
    fn take_deferred_result(&mut self) -> ffi::DeferredResult {
        match self.deferred_result.take() {
            Some(value) => ffi::DeferredResult { present: true, value },
            None => ffi::DeferredResult { present: false, value: 0 },
        }
    }

    fn read_offset(&self) -> i32 {
        self.read_offset
    }
    fn advance_read(&mut self, result: i32) {
        self.read_offset = self.read_offset.wrapping_add(result);
    }
    fn compressed_offset(&self) -> usize {
        self.compressed_offset
    }
    fn advance_compressed(&mut self, consumed: usize) {
        self.compressed_offset = self.compressed_offset.wrapping_add(consumed);
    }
    fn reset_compressed(&mut self) {
        self.compressed_offset = 0;
    }

    fn read_target(
        &self,
        entry: bool,
        network: bool,
        writer: bool,
        partial: bool,
        size: i32,
        network_only: bool,
        compressed: bool,
    ) -> ffi::ReadTarget {
        if !entry {
            if network {
                ffi::ReadTarget::Network
            } else {
                ffi::ReadTarget::None
            }
        } else if !writer {
            ffi::ReadTarget::Cache
        } else if partial {
            if network {
                ffi::ReadTarget::Writer
            } else {
                ffi::ReadTarget::Cache
            }
        } else if self.read_offset == size || network_only || compressed {
            ffi::ReadTarget::Writer
        } else {
            debug_assert!(self.read_offset < size);
            ffi::ReadTarget::Cache
        }
    }

    fn partial_read_finished(&self, truncated: bool, last: bool) -> bool {
        !truncated && (last || self.mode == WRITE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffi::ReadTarget;

    #[test]
    fn externally_validated_read_only_request_misses_and_head_never_creates() {
        let mut state = new_transaction_state();
        assert!(!state.configure_access(true, true, false, true, false, false).success);
        assert_eq!(state.mode(), NO_ACCESS);
        assert!(state.configure_access(true, false, true, false, false, true).success);
        assert_eq!(state.mode(), NO_ACCESS);
        assert!(state.configure_access(true, false, false, true, false, true).success);
        assert_eq!(state.mode(), UPDATE);
        assert!(!state.configure_access(true, true, true, false, false, false).success);
    }

    #[test]
    fn parallel_cache_completion_releases_deferred_network_error_once() {
        let mut state = new_transaction_state();
        state.set_cache_pending(true);
        state.begin_parallel_cache_io();
        state.defer_network_result(-101);
        state.end_parallel_cache_io();
        assert!(!state.waiting_for_cache() && !state.cache_pending());
        assert_eq!(state.take_deferred_result().value, -101);
        assert!(!state.take_deferred_result().present);
    }

    #[test]
    fn writer_reads_cache_prefix_unless_using_partial_network_or_compressed_entry() {
        let mut state = new_transaction_state();
        assert!(matches!(state.read_target(true, false, true, false, 4, false, false),
                         ReadTarget::Cache));
        state.advance_compressed(4);
        assert_eq!(state.read_offset(), 0);
        assert!(matches!(state.read_target(true, false, true, false, 4, false, true),
                         ReadTarget::Writer));
        assert!(matches!(state.read_target(true, true, true, true, 0, false, false),
                         ReadTarget::Writer));
        state.advance_read(4);
        assert!(matches!(state.read_target(true, false, true, false, 4, false, false),
                         ReadTarget::Writer));
    }
}
