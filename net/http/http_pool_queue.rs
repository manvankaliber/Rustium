// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Scheduling for one destination. Identities are nonzero, opaque native job
//! keys. Only the owner on the network sequence can resolve a key to a Job.
//! No Rust reference survives a notification or a socket cancellation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Bound::{Excluded, Unbounded};

#[cxx::bridge(namespace = "net::stream_pool")]
mod ffi {
    extern "Rust" {
        type JobQueue;
        fn new_job_queue(levels: usize) -> Box<JobQueue>;
        fn enqueue_request(self: &mut JobQueue, id: usize, priority: u8);
        fn enqueue_preconnect(self: &mut JobQueue, id: usize, tcp_attempts: usize);
        fn set_exceptions(
            self: &mut JobQueue,
            id: usize,
            ignore_limits: bool,
            disable_pooling: bool,
        );
        fn request_count(self: &JobQueue) -> usize;
        fn preconnect_count(self: &JobQueue) -> usize;
        fn ignoring_limits(self: &JobQueue) -> usize;
        fn pooling_enabled(self: &JobQueue) -> bool;
        fn priority(self: &JobQueue, idle: u8) -> u8;
        fn reprioritize(self: &mut JobQueue, id: usize, priority: u8);
        fn take_request(self: &mut JobQueue) -> usize;
        fn max_tcp_attempts(self: &JobQueue) -> usize;
        fn next_preconnect(self: &mut JobQueue, after: usize, tcp_completion: bool) -> usize;
        fn cancel(self: &mut JobQueue, id: usize, preconnect: bool) -> bool;
        fn finish(self: &mut JobQueue, id: usize);
    }
}

struct JobQueue {
    requests: Vec<VecDeque<usize>>,
    count: usize,
    // Preserve std::set<Job*> order for simultaneous completions. A QUIC-only
    // preconnect waits for a session, regardless of the number of TCP attempts.
    preconnects: BTreeMap<usize, Option<usize>>,
    unlimited: BTreeSet<usize>,
    no_pooling: BTreeSet<usize>,
}

fn new_job_queue(levels: usize) -> Box<JobQueue> {
    Box::new(JobQueue {
        requests: vec![VecDeque::new(); levels],
        count: 0,
        preconnects: BTreeMap::new(),
        unlimited: BTreeSet::new(),
        no_pooling: BTreeSet::new(),
    })
}

impl JobQueue {
    fn enqueue_request(&mut self, id: usize, priority: u8) {
        self.requests[usize::from(priority)].push_back(id);
        self.count += 1;
    }

    fn enqueue_preconnect(&mut self, id: usize, tcp_attempts: usize) {
        let remaining = (tcp_attempts != 0).then_some(tcp_attempts);
        assert!(self.preconnects.insert(id, remaining).is_none());
    }

    fn set_exceptions(&mut self, id: usize, ignore_limits: bool, disable_pooling: bool) {
        if ignore_limits {
            self.unlimited.insert(id);
        }
        if disable_pooling {
            self.no_pooling.insert(id);
        }
    }

    fn request_count(&self) -> usize {
        self.count
    }

    fn preconnect_count(&self) -> usize {
        self.preconnects.len()
    }

    fn ignoring_limits(&self) -> usize {
        self.unlimited.len()
    }

    fn pooling_enabled(&self) -> bool {
        self.no_pooling.is_empty()
    }

    fn priority(&self, idle: u8) -> u8 {
        self.requests.iter().rposition(|q| !q.is_empty()).map_or(idle, |p| p as u8)
    }

    fn reprioritize(&mut self, id: usize, priority: u8) {
        let new = usize::from(priority);
        for (old, queue) in self.requests.iter_mut().enumerate().rev() {
            if let Some(position) = queue.iter().position(|&key| key == id) {
                // Repeating the current priority must not disturb FIFO order.
                if old != new {
                    queue.remove(position);
                    self.requests[new].push_back(id);
                }
                return;
            }
        }
        // The job may already have completed or be a preconnect.
    }

    fn take_request(&mut self) -> usize {
        let Some(id) = self.requests.iter_mut().rev().find_map(VecDeque::pop_front) else {
            return 0;
        };
        self.count -= 1;
        // The owner synchronously cancels excess sockets after removing the
        // limits exemption but before releasing the H2 pooling restriction.
        self.unlimited.remove(&id);
        id
    }

    fn max_tcp_attempts(&self) -> usize {
        self.preconnects.values().flatten().copied().max().unwrap_or_default()
    }

    fn next_preconnect(&mut self, after: usize, tcp_completion: bool) -> usize {
        // Resume by identity after each notification. Advance each remaining
        // job exactly once for this TCP completion, including failed attempts.
        let mut next = None;
        for (&id, remaining) in self.preconnects.range_mut((Excluded(after), Unbounded)) {
            if tcp_completion {
                let Some(count) = remaining else { continue };
                *count -= 1;
                if *count > 0 {
                    continue;
                }
            }
            next = Some(id);
            break;
        }
        let Some(id) = next else { return 0 };
        self.preconnects.remove(&id);
        id
    }

    fn cancel(&mut self, id: usize, preconnect: bool) -> bool {
        if preconnect {
            return self.preconnects.remove(&id).is_some();
        }
        for queue in self.requests.iter_mut().rev() {
            if let Some(position) = queue.iter().position(|&key| key == id) {
                queue.remove(position);
                self.count -= 1;
                return true;
            }
        }
        false
    }

    fn finish(&mut self, id: usize) {
        self.unlimited.remove(&id);
        self.no_pooling.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_priorities_and_cancellation() {
        let mut queue = new_job_queue(6);
        for (id, priority) in [(1, 0), (2, 4), (3, 5), (4, 5), (5, 2)] {
            queue.enqueue_request(id, priority);
        }
        queue.reprioritize(3, 5);
        queue.reprioritize(2, 5);
        queue.reprioritize(99, 4);
        assert!(queue.cancel(5, false));
        assert!(!queue.cancel(5, false));
        assert_eq!(queue.request_count(), 4);
        assert_eq!(queue.priority(1), 5);
        assert_eq!(queue.take_request(), 3);
        assert_eq!(queue.take_request(), 4);
        assert_eq!(queue.take_request(), 2);
        assert_eq!(queue.priority(1), 0);
        assert_eq!(queue.take_request(), 1);
        assert_eq!(queue.take_request(), 0);
        assert_eq!(queue.priority(1), 1);
    }

    #[test]
    fn exemptions_end_in_the_same_order_as_socket_cancellation() {
        let mut queue = new_job_queue(6);
        queue.enqueue_request(1, 3);
        queue.enqueue_preconnect(2, 0);
        queue.set_exceptions(1, true, true);
        queue.set_exceptions(2, true, false);
        assert_eq!(queue.ignoring_limits(), 2);
        assert!(queue.cancel(2, true));
        queue.finish(2);
        assert_eq!(queue.ignoring_limits(), 1);
        assert_eq!(queue.take_request(), 1);
        assert_eq!(queue.ignoring_limits(), 0);
        assert!(!queue.pooling_enabled());
        queue.finish(1);
        assert!(queue.pooling_enabled());
    }

    #[test]
    fn staggered_preconnects_decrement_once_and_skip_quic_only_jobs() {
        let mut queue = new_job_queue(6);
        for (id, attempts) in [(9, 2), (7, 1), (6, 0), (5, 2), (4, 1)] {
            queue.enqueue_preconnect(id, attempts);
        }
        assert_eq!(queue.max_tcp_attempts(), 2);
        assert_eq!(queue.next_preconnect(0, true), 4);
        assert_eq!(queue.next_preconnect(4, true), 7);
        assert_eq!(queue.next_preconnect(7, true), 0);
        assert_eq!(queue.preconnect_count(), 3);
        assert_eq!(queue.max_tcp_attempts(), 1);
        assert_eq!(queue.next_preconnect(0, true), 5);
        assert_eq!(queue.next_preconnect(5, true), 9);
        assert_eq!(queue.next_preconnect(9, true), 0);
        assert_eq!(queue.max_tcp_attempts(), 0);
        assert_eq!(queue.next_preconnect(0, false), 6);
        assert_eq!(queue.next_preconnect(0, false), 0);
        assert_eq!(queue.preconnect_count(), 0);
    }
}
