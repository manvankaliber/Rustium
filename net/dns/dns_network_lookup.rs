// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use crate::errors::{ERR_INTERNET_DISCONNECTED, ERR_NAME_NOT_RESOLVED};
use std::collections::VecDeque;

#[cxx::bridge(namespace = "net::dns_lookup_state")]
mod ffi {
    struct SystemAttempt {
        number: u32,
        schedule_retry: bool,
        retry_multiplier: f64,
    }

    extern "Rust" {
        type SystemLookup;
        fn new_system_lookup() -> Box<SystemLookup>;
        fn start_attempt(self: &mut SystemLookup, max_retries: usize, factor: u32)
            -> SystemAttempt;
        fn complete(self: &mut SystemLookup, attempt: u32) -> bool;
        fn normalize_result(error: i32, empty: bool, offline: bool) -> i32;

        type TransactionState;
        fn new_transaction_state() -> Box<TransactionState>;
        fn push_name(self: &mut TransactionState, name: &[u8]);
        fn pop_name(self: &mut TransactionState);
        fn front_name(self: &TransactionState) -> &[u8];
        fn name_count(self: &TransactionState) -> usize;
        fn tcp_retried(self: &TransactionState) -> bool;
        fn set_tcp_retried(self: &mut TransactionState, retried: bool);
        fn attempt_count(self: &TransactionState) -> i32;
        fn set_attempt_count(self: &mut TransactionState, count: i32);
    }
}

struct SystemLookup {
    attempts: u32,
    completed: bool,
}

fn new_system_lookup() -> Box<SystemLookup> {
    Box::new(SystemLookup { attempts: 0, completed: false })
}

impl SystemLookup {
    fn start_attempt(&mut self, max_retries: usize, factor: u32) -> ffi::SystemAttempt {
        assert!(!self.completed);
        self.attempts = self.attempts.checked_add(1).expect("system DNS attempt count exhausted");
        let schedule_retry = self.attempts as usize <= max_retries;
        ffi::SystemAttempt {
            number: self.attempts,
            schedule_retry,
            retry_multiplier: if schedule_retry {
                f64::from(factor).powf(f64::from(self.attempts - 1))
            } else {
                0.0
            },
        }
    }

    fn complete(&mut self, attempt: u32) -> bool {
        if self.completed || attempt == 0 || attempt > self.attempts {
            return false;
        }
        self.completed = true;
        true
    }
}

fn normalize_result(error: i32, empty: bool, offline: bool) -> i32 {
    let normalized = if error == 0 && empty { ERR_NAME_NOT_RESOLVED } else { error };
    if normalized != 0 && offline {
        ERR_INTERNET_DISCONNECTED
    } else {
        normalized
    }
}

#[derive(Default)]
struct TransactionState {
    names: VecDeque<Vec<u8>>,
    tcp_retried: bool,
    attempt_count: i32,
}

fn new_transaction_state() -> Box<TransactionState> {
    Box::default()
}

impl TransactionState {
    fn push_name(&mut self, name: &[u8]) {
        self.names.push_back(name.to_vec());
    }
    fn pop_name(&mut self) {
        self.names.pop_front().expect("DNS search queue is empty");
    }
    fn front_name(&self) -> &[u8] {
        self.names.front().expect("DNS search queue is empty")
    }
    fn name_count(&self) -> usize {
        self.names.len()
    }
    fn tcp_retried(&self) -> bool {
        self.tcp_retried
    }
    fn set_tcp_retried(&mut self, retried: bool) {
        self.tcp_retried = retried;
    }
    fn attempt_count(&self) -> i32 {
        self.attempt_count
    }
    fn set_attempt_count(&mut self, count: i32) {
        self.attempt_count = count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_worker_to_report_wins_even_after_a_retry_starts() {
        let mut lookup = new_system_lookup();
        let first = lookup.start_attempt(2, 3);
        let retry = lookup.start_attempt(2, 3);
        let last = lookup.start_attempt(2, 3);
        assert!(first.schedule_retry);
        assert_eq!(retry.retry_multiplier, 3.0);
        assert!(!last.schedule_retry);
        assert!(lookup.complete(first.number));
        assert!(!lookup.complete(retry.number));
    }

    #[test]
    fn empty_success_and_offline_failures_are_distinct() {
        assert_eq!(normalize_result(0, true, false), ERR_NAME_NOT_RESOLVED);
        assert_eq!(normalize_result(0, true, true), ERR_INTERNET_DISCONNECTED);
        assert_eq!(normalize_result(0, false, true), 0);
    }
}
