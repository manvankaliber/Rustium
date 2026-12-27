// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Scheduling for the transport socket pool. Sockets, request handles and
//! posted callbacks stay with their owning sequence. Each call consumes a
//! snapshot or advances an operation in place without retaining any borrow.

use super::{socket_pool_policy, ERR_IO_PENDING, OK};
use ffi::{Batch, BatchOutcome, Completion, Delivery, GroupStatus, JobKind, Pending, Propagation};

#[cxx::bridge(namespace = "net::transport_pool")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Pending {
        Remove,
        Wait,
        Serve,
    }

    struct GroupStatus {
        slots: usize,
        available: bool,
        wants_slot: bool,
        pending: Pending,
    }

    // One barrier entry per requested socket, even for an attempt that did
    // not run because another request filled the group first.
    struct Batch {
        target: usize,
        attempts: usize,
        pending: usize,
        last: i32,
    }

    struct BatchOutcome {
        log_result: i32,
        return_result: i32,
        barrier_fill_count: usize,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Propagation {
        Succeed,
        CheckGroup,
        Acquire,
        Fail,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum JobKind {
        // Synchronous return from Connect(), including ERR_IO_PENDING.
        Preconnect,
        Request,
        // A later completion, after matching against the current request queue.
        Unclaimed,
        Queued,
        Bound,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Delivery {
        RetainJob,
        PoolSocket,
        Discard,
        FailBound,
        RetryBound,
        HandOut,
    }

    struct Completion {
        delivery: Delivery,
        register_barrier: bool,
        arm_backup: bool,
        save_error: bool,
        release_capacity: bool,
        wake_waiters: bool,
    }

    extern "Rust" {
        fn group_status(
            active: usize,
            idle: usize,
            jobs: usize,
            bound: usize,
            waiting: usize,
            limit: usize,
        ) -> GroupStatus;
        fn globally_limited(handed_out: usize, connecting: usize, soft_cap: usize) -> bool;
        fn start_batch(requested: usize, limit: usize) -> Batch;
        fn needs_attempt(self: &Batch, occupied: usize) -> bool;
        fn record(self: &mut Batch, result: i32) -> bool;
        fn finish(self: &Batch) -> BatchOutcome;
        fn propagate_results(enabled: bool, results: &[i32]) -> Propagation;
        fn inspect_group(idle: usize) -> Propagation;
        fn acquired(result: i32) -> Propagation;
        fn completion(
            kind: JobKind,
            result: i32,
            has_socket: bool,
            allow_backup: bool,
            empty: bool,
            pending_error: i32,
            job_generation: i64,
            group_generation: i64,
        ) -> Completion;
        fn disconnect_cancelled(result: i32, cancel_job: bool, waiting: usize) -> bool;
    }
}

fn group_status(
    active: usize,
    idle: usize,
    jobs: usize,
    bound: usize,
    waiting: usize,
    limit: usize,
) -> GroupStatus {
    // Jobs bound to a proxy authentication request are no longer in the
    // unbound job list. They occupy slots but cannot serve other requests.
    let slots = active.saturating_add(idle).saturating_add(jobs).saturating_add(bound);
    let available = slots < limit;
    let wants_slot = available && waiting > jobs;
    let pending = if slots == 0 && waiting == 0 {
        Pending::Remove
    } else if waiting > 0 && (idle > 0 || wants_slot) {
        Pending::Serve
    } else {
        Pending::Wait
    };
    GroupStatus { slots, available, wants_slot, pending }
}

fn globally_limited(handed_out: usize, connecting: usize, soft_cap: usize) -> bool {
    // Idle sockets can be purged, so they cannot stall the global pool.
    handed_out.saturating_add(connecting) >= soft_cap
}

fn start_batch(requested: usize, limit: usize) -> Batch {
    Batch { target: requested.min(limit), attempts: 0, pending: 0, last: OK }
}

impl Batch {
    fn needs_attempt(&self, occupied: usize) -> bool {
        self.attempts < self.target && occupied < self.target
    }

    // A terminal result can delete the group synchronously. The caller must
    // stop before using its cached group pointer again in that case.
    fn record(&mut self, result: i32) -> bool {
        self.attempts += 1;
        self.last = result;
        if result == ERR_IO_PENDING {
            self.pending += 1;
        }
        result >= OK || result == ERR_IO_PENDING
    }

    fn finish(&self) -> BatchOutcome {
        let outcome =
            super::rust_transport_preconnect_request_finish(self.last, self.target, self.pending);
        BatchOutcome {
            log_result: outcome.log_result,
            return_result: outcome.return_result,
            barrier_fill_count: outcome.barrier_fill_count,
        }
    }
}

fn propagate_results(enabled: bool, results: &[i32]) -> Propagation {
    if !enabled {
        return Propagation::Succeed;
    }
    // A successful preconnect wins over any negative error in the batch.
    // Preserve the signed maximum for all results, including positive values.
    match results.iter().copied().max() {
        Some(OK) => Propagation::CheckGroup,
        _ => Propagation::Fail,
    }
}

fn inspect_group(idle: usize) -> Propagation {
    // Another request may already have consumed every successful socket.
    if idle == 0 {
        Propagation::Succeed
    } else {
        Propagation::Acquire
    }
}

fn acquired(result: i32) -> Propagation {
    // A replacement connection started by Init() belongs to this temporary
    // handle. It must be cancelled before posting a failure to the caller.
    if result == OK {
        Propagation::Succeed
    } else {
        Propagation::Fail
    }
}

fn completion(
    kind: JobKind,
    result: i32,
    has_socket: bool,
    allow_backup: bool,
    empty: bool,
    pending_error: i32,
    job_generation: i64,
    group_generation: i64,
) -> Completion {
    use socket_pool_policy::BoundCompletion;
    let synchronous = matches!(kind, JobKind::Preconnect | JobKind::Request);
    let delivery = if synchronous && result == ERR_IO_PENDING {
        Delivery::RetainJob
    } else if kind == JobKind::Bound {
        // A flush wins over a stale generation, even for a successful job.
        match socket_pool_policy::rust_transport_bound_completion(
            pending_error != OK,
            job_generation,
            group_generation,
        ) {
            BoundCompletion::FailWithPendingError => Delivery::FailBound,
            BoundCompletion::Requeue => Delivery::RetryBound,
            BoundCompletion::Deliver => Delivery::HandOut,
        }
    } else if matches!(kind, JobKind::Preconnect | JobKind::Unclaimed) {
        if result == OK {
            Delivery::PoolSocket
        } else {
            Delivery::Discard
        }
    } else {
        Delivery::HandOut
    };

    // A failed job can carry a socket (e.g. a certificate error). The slot
    // stays occupied when that socket is handed to the caller. A successful
    // unclaimed socket wakes waiters without releasing the pool's capacity.
    let retain = delivery == Delivery::RetainJob;
    let hand_out = delivery == Delivery::HandOut;
    let release_capacity =
        !synchronous && delivery != Delivery::PoolSocket && !(hand_out && has_socket);
    Completion {
        delivery,
        register_barrier: retain && kind == JobKind::Preconnect,
        arm_backup: retain && allow_backup && empty,
        save_error: hand_out && result != OK,
        release_capacity,
        wake_waiters: release_capacity || kind == JobKind::Unclaimed,
    }
}

fn disconnect_cancelled(result: i32, cancel_job: bool, waiting: usize) -> bool {
    result != OK || (cancel_job && waiting == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    const FAILED: i32 = -2;
    const FLUSHED: i32 = -21;

    #[test]
    fn demand_counts_bound_jobs_and_distinguishes_group_limits() {
        for active in 0..=2 {
            for idle in 0..=2 {
                for jobs in 0..=2 {
                    for bound in 0..=2 {
                        for waiting in 0..=3 {
                            for limit in 0..=8 {
                                let status =
                                    group_status(active, idle, jobs, bound, waiting, limit);
                                let used = active + jobs + idle + bound;
                                let wants = used < limit && waiting > jobs;
                                assert_eq!(status.slots, used);
                                assert_eq!(status.available, used < limit);
                                assert_eq!(status.wants_slot, wants);
                                assert_eq!(status.pending == Pending::Remove,
                                           used == 0 && waiting == 0);
                                assert_eq!(status.pending == Pending::Serve,
                                           waiting > 0 && (idle != 0 || wants));
                            }
                        }
                    }
                }
            }
        }
        assert!(!globally_limited(1, 2, 4));
        assert!(globally_limited(1, 3, 4));
        assert!(globally_limited(0, 0, 0));
        assert!(!group_status(usize::MAX, 1, 1, 0, 2, usize::MAX).available);
    }

    #[test]
    fn batch_accounts_for_existing_slots_and_a_late_sync_failure() {
        let mut batch = start_batch(usize::MAX, 4);
        assert!(batch.needs_attempt(2));
        assert!(batch.record(ERR_IO_PENDING));
        assert!(!batch.needs_attempt(4));
        assert!(batch.needs_attempt(3));
        assert!(!batch.record(FAILED));
        let out = batch.finish();
        assert_eq!(out.return_result, ERR_IO_PENDING);
        assert_eq!(out.log_result, FAILED);
        assert_eq!(out.barrier_fill_count, 3);

        let mut batch = start_batch(4, 3);
        for _ in 0..3 {
            assert!(batch.needs_attempt(0));
            assert!(batch.record(ERR_IO_PENDING));
        }
        assert!(!batch.needs_attempt(0));
        let out = batch.finish();
        assert_eq!((out.log_result, out.return_result, out.barrier_fill_count),
                   (OK, ERR_IO_PENDING, 0));
        for (requested, limit) in [(0, 4), (4, 0), (0, 0)] {
            let empty = start_batch(requested, limit);
            assert!(!empty.needs_attempt(0));
            assert_eq!(empty.finish().return_result, OK);
        }
    }

    #[test]
    fn propagation_observes_group_only_after_a_successful_batch() {
        assert_eq!(propagate_results(false, &[]), Propagation::Succeed);
        assert_eq!(propagate_results(false, &[FAILED]), Propagation::Succeed);
        assert_eq!(propagate_results(true, &[FLUSHED, FAILED]), Propagation::Fail);
        assert_eq!(propagate_results(true, &[FAILED, OK]), Propagation::CheckGroup);
        assert_eq!(propagate_results(true, &[OK, FAILED]), Propagation::CheckGroup);
        assert_eq!(propagate_results(true, &[OK, 1]), Propagation::Fail);
        assert_eq!(inspect_group(0), Propagation::Succeed);
        assert_eq!(inspect_group(1), Propagation::Acquire);
        assert_eq!(acquired(OK), Propagation::Succeed);
        assert_eq!(acquired(ERR_IO_PENDING), Propagation::Fail);
        assert_eq!(acquired(FAILED), Propagation::Fail);
    }

    #[test]
    fn synchronous_attempts_and_backup_timers() {
        for kind in [JobKind::Preconnect, JobKind::Request] {
            for enabled in [false, true] {
                for empty in [false, true] {
                    let p = completion(kind, ERR_IO_PENDING, false, enabled, empty, OK, 0, 0);
                    assert_eq!(p.delivery, Delivery::RetainJob);
                    assert_eq!(p.register_barrier, kind == JobKind::Preconnect);
                    assert_eq!(p.arm_backup, enabled && empty);
                    assert!(!p.release_capacity && !p.wake_waiters);
                }
            }
        }
        for result in [FAILED, OK] {
            let p = completion(JobKind::Preconnect, result, true, true, true, OK, 0, 0);
            assert_eq!(p.delivery, if result == OK { Delivery::PoolSocket } else { Delivery::Discard });
            assert!(!p.register_barrier && !p.arm_backup && !p.save_error);
            let p = completion(JobKind::Request, result, true, true, true, OK, 0, 0);
            assert_eq!(p.delivery, Delivery::HandOut);
            assert_eq!(p.save_error, result != OK);
        }
    }

    #[test]
    fn flush_precedes_generation_and_failed_connections_may_have_a_socket() {
        for result in [OK, FAILED] {
            for socket in [false, true] {
                for generation in [6, 7] {
                    let p = completion(
                        JobKind::Bound,
                        result,
                        socket,
                        false,
                        false,
                        FLUSHED,
                        generation,
                        7,
                    );
                    assert_eq!(p.delivery, Delivery::FailBound);
                    assert!(p.release_capacity && p.wake_waiters && !p.save_error);
                }
                let p = completion(JobKind::Bound, result, socket, false, false, OK, 6, 7);
                assert_eq!(p.delivery, Delivery::RetryBound);
                assert!(p.release_capacity && p.wake_waiters);
                for kind in [JobKind::Queued, JobKind::Bound] {
                    let p = completion(kind, result, socket, false, false, OK, 7, 7);
                    assert_eq!(p.delivery, Delivery::HandOut);
                    assert_eq!(p.save_error, result != OK);
                    assert_eq!(p.wake_waiters, !socket);
                    assert_eq!(p.release_capacity, !socket);
                }
            }
            let p = completion(JobKind::Unclaimed, result, true, false, false, OK, 0, 7);
            assert!(p.wake_waiters);
            assert_eq!(p.release_capacity, result != OK);
            assert_eq!(p.delivery, if result == OK { Delivery::PoolSocket } else { Delivery::Discard });
        }
        assert!(disconnect_cancelled(FAILED, false, 1));
        assert!(!disconnect_cancelled(OK, false, 0));
        assert!(!disconnect_cancelled(OK, true, 1));
        assert!(disconnect_cancelled(OK, true, 0));
    }
}
