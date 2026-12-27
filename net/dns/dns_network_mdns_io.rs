// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use crate::errors::ERR_IO_PENDING;
use std::collections::VecDeque;

#[cxx::bridge(namespace = "net::dns_mdns_io")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum RefreshAction {
        None,
        Cancel,
        Schedule,
    }

    struct RefreshPlan {
        action: RefreshAction,
        first_at: i64,
        second_at: i64,
    }

    extern "Rust" {
        type Sends;
        fn new_sends() -> Box<Sends>;
        fn push(self: &mut Sends) -> usize;
        fn take(self: &mut Sends) -> usize;
        fn submitted(self: &mut Sends, result: i32) -> bool;
        fn complete(self: &mut Sends, result: i32) -> bool;

        type Batch;
        fn new_batch(count: usize) -> Box<Batch>;
        fn record_result(self: &mut Batch, id: usize, failure: bool) -> bool;
        fn cancel_pending(self: &mut Batch) -> Vec<usize>;
        fn result_indices(self: &Batch) -> Vec<usize>;

        type Refresh;
        fn new_refresh() -> Box<Refresh>;
        fn set_refresh(self: &mut Refresh, active: bool, started: bool) -> RefreshPlan;
        fn record(self: &mut Refresh, ttl: u32, at: i64) -> RefreshPlan;
    }
}

struct Sends {
    queue: VecDeque<usize>,
    next_id: usize,
    in_flight: bool,
}

fn new_sends() -> Box<Sends> {
    Box::new(Sends { queue: VecDeque::new(), next_id: 1, in_flight: false })
}

impl Sends {
    fn push(&mut self) -> usize {
        let id = self.next_id;
        self.next_id = id.checked_add(1).expect("exhausted mDNS send identities");
        self.queue.push_back(id);
        id
    }

    fn take(&mut self) -> usize {
        if self.in_flight {
            return 0;
        }
        let Some(id) = self.queue.pop_front() else { return 0 };
        self.in_flight = true;
        id
    }

    fn submitted(&mut self, result: i32) -> bool {
        assert!(self.in_flight);
        self.in_flight = result == ERR_IO_PENDING;
        result < 0 && !self.in_flight
    }

    fn complete(&mut self, result: i32) -> bool {
        assert!(self.in_flight);
        self.in_flight = false;
        // The asynchronous provider completion reports OK rather than bytes.
        result != 0
    }
}

#[derive(Default)]
struct Refresh {
    active: bool,
    updated_at: i64,
    ttl: u32,
}

fn new_refresh() -> Box<Refresh> {
    Box::default()
}

impl Refresh {
    fn set_refresh(&mut self, active: bool, started: bool) -> ffi::RefreshPlan {
        self.active = active;
        if !started {
            return Self::empty(ffi::RefreshAction::None);
        }
        if !active {
            return Self::empty(ffi::RefreshAction::Cancel);
        }
        self.plan()
    }

    fn record(&mut self, ttl: u32, at: i64) -> ffi::RefreshPlan {
        self.ttl = ttl;
        self.updated_at = at;
        self.plan()
    }

    fn empty(action: ffi::RefreshAction) -> ffi::RefreshPlan {
        ffi::RefreshPlan { action, first_at: 0, second_at: 0 }
    }

    fn plan(&self) -> ffi::RefreshPlan {
        if !self.active || self.updated_at == 0 {
            return Self::empty(ffi::RefreshAction::None);
        }
        if self.ttl == 0 {
            return Self::empty(ffi::RefreshAction::Cancel);
        }
        ffi::RefreshPlan {
            action: ffi::RefreshAction::Schedule,
            first_at: self.updated_at.saturating_add(i64::from(self.ttl) * 850_000),
            second_at: self.updated_at.saturating_add(i64::from(self.ttl) * 950_000),
        }
    }
}

struct Batch {
    results: Vec<Option<bool>>,
    remaining: usize,
}

fn new_batch(count: usize) -> Box<Batch> {
    Box::new(Batch { results: vec![None; count], remaining: count })
}

impl Batch {
    fn record_result(&mut self, id: usize, failure: bool) -> bool {
        assert!(self.results[id].replace(failure).is_none());
        self.remaining -= 1;
        failure || self.remaining == 0
    }

    fn cancel_pending(&mut self) -> Vec<usize> {
        let cancelled = self
            .results
            .iter_mut()
            .enumerate()
            .filter_map(|(id, result)| {
                if result.is_none() {
                    *result = Some(true);
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
        self.remaining = 0;
        cancelled
    }

    fn result_indices(&self) -> Vec<usize> {
        assert_eq!(self.remaining, 0);
        if let Some(first_error) = self.results.iter().position(|result| *result == Some(true)) {
            vec![first_error]
        } else {
            (0..self.results.len()).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_one_send_is_in_flight_and_errors_allow_fifo_to_resume() {
        let mut sends = new_sends();
        let a = sends.push();
        let b = sends.push();
        assert_eq!(sends.take(), a);
        assert!(!sends.submitted(ERR_IO_PENDING));
        assert_eq!(sends.take(), 0);
        assert!(sends.complete(crate::errors::ERR_FAILED));
        assert_eq!(sends.take(), b);
        assert!(!sends.submitted(1));
        assert_eq!(sends.take(), 0);
    }

    #[test]
    fn failing_query_cancels_only_pending_and_preserves_query_order() {
        let mut batch = new_batch(3);
        assert!(!batch.record_result(2, false));
        assert!(batch.record_result(1, true));
        assert_eq!(batch.cancel_pending(), [0]);
        assert_eq!(batch.result_indices(), [0]);
    }

    #[test]
    fn deferred_refresh_and_goodbye_cancel() {
        let mut refresh = new_refresh();
        assert_eq!(refresh.record(10, 5).action, ffi::RefreshAction::None);
        let plan = refresh.set_refresh(true, true);
        assert_eq!(plan.action, ffi::RefreshAction::Schedule);
        assert_eq!(plan.first_at, 8_500_005);
        assert_eq!(plan.second_at, 9_500_005);
        assert_eq!(refresh.record(0, 10).action, ffi::RefreshAction::Cancel);
    }
}
