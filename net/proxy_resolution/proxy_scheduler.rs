// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::{BTreeMap, HashMap, VecDeque};

#[cxx::bridge(namespace = "net::proxy_scheduler")]
mod ffi {
    enum SubmitKind {
        Dispatch,
        Queue,
        Provision,
    }

    struct Submission {
        kind: SubmitKind,
        worker: usize,
        thread_number: i32,
    }

    enum CompletionKind {
        Idle,
        Dispatch,
        Discard,
        Retire,
    }

    struct Completion {
        kind: CompletionKind,
        job: usize,
    }

    struct Shutdown {
        pending: Vec<usize>,
        workers: Vec<usize>,
    }

    extern "Rust" {
        type Scheduler;

        fn new_scheduler(max_workers: usize) -> Box<Scheduler>;
        fn reserve_job(self: &mut Scheduler) -> usize;
        fn submit(self: &mut Scheduler, job: usize) -> Submission;
        fn cancel(self: &mut Scheduler, job: usize);
        fn should_deliver(self: &Scheduler, job: usize) -> bool;
        fn worker_ready(self: &mut Scheduler, worker: usize, has_resolver: bool) -> Completion;
        fn take_next(self: &mut Scheduler, worker: usize) -> Completion;
        fn shutdown(self: &mut Scheduler) -> Shutdown;
    }
}

#[derive(Clone, Copy)]
enum Worker {
    Idle,
    Provisioning,
    Running(usize),
    Draining,
}

// Only the origin thread accesses this state. C++ applies the returned
// transitions and owns the job payloads, worker threads and resolvers.
struct Scheduler {
    max_workers: usize,
    next_worker: usize,
    next_job: usize,
    // Preserve worker-creation order when selecting an idle worker.
    workers: BTreeMap<usize, Worker>,
    pending: VecDeque<usize>,
    cancelled: HashMap<usize, bool>,
}

fn new_scheduler(max_workers: usize) -> Box<Scheduler> {
    Box::new(Scheduler {
        max_workers,
        next_worker: 1,
        next_job: 1,
        workers: BTreeMap::from([(0, Worker::Idle)]),
        pending: VecDeque::new(),
        cancelled: HashMap::new(),
    })
}

impl Scheduler {
    fn reserve_job(&mut self) -> usize {
        let job = self.next_job;
        self.next_job = job.checked_add(1).expect("exhausted proxy job IDs");
        self.cancelled.insert(job, false);
        job
    }

    fn submit(&mut self, job: usize) -> ffi::Submission {
        if let Some((&id, worker)) =
            self.workers.iter_mut().find(|(_, worker)| matches!(**worker, Worker::Idle))
        {
            debug_assert!(self.pending.is_empty());
            *worker = Worker::Running(job);
            return ffi::Submission {
                kind: ffi::SubmitKind::Dispatch,
                worker: id,
                thread_number: 0,
            };
        }

        self.pending.push_back(job);
        if self.workers.len() < self.max_workers {
            let id = self.next_worker;
            self.next_worker = id.checked_add(1).expect("exhausted proxy worker IDs");
            self.workers.insert(id, Worker::Provisioning);
            return ffi::Submission {
                kind: ffi::SubmitKind::Provision,
                worker: id,
                thread_number: i32::try_from(id).unwrap_or(i32::MAX),
            };
        }

        ffi::Submission { kind: ffi::SubmitKind::Queue, worker: 0, thread_number: 0 }
    }

    fn cancel(&mut self, job: usize) {
        if let Some(cancelled) = self.cancelled.get_mut(&job) {
            *cancelled = true;
        }
    }

    fn should_deliver(&self, job: usize) -> bool {
        self.cancelled.get(&job) == Some(&false)
    }

    fn worker_ready(&mut self, worker: usize, has_resolver: bool) -> ffi::Completion {
        match self.workers[&worker] {
            Worker::Running(job) => {
                self.cancelled.remove(&job);
            }
            Worker::Provisioning if !has_resolver => {
                self.workers.remove(&worker);
                return ffi::Completion { kind: ffi::CompletionKind::Retire, job: 0 };
            }
            Worker::Provisioning => {}
            Worker::Idle | Worker::Draining => {
                unreachable!("only a busy proxy worker can complete a job")
            }
        }
        *self.workers.get_mut(&worker).unwrap() = Worker::Draining;
        self.take_next(worker)
    }

    fn take_next(&mut self, worker: usize) -> ffi::Completion {
        debug_assert!(matches!(self.workers[&worker], Worker::Draining));
        let Some(job) = self.pending.pop_front() else {
            *self.workers.get_mut(&worker).unwrap() = Worker::Idle;
            return ffi::Completion { kind: ffi::CompletionKind::Idle, job: 0 };
        };
        if self.should_deliver(job) {
            *self.workers.get_mut(&worker).unwrap() = Worker::Running(job);
            return ffi::Completion { kind: ffi::CompletionKind::Dispatch, job };
        }
        self.cancelled.remove(&job);
        ffi::Completion { kind: ffi::CompletionKind::Discard, job }
    }

    fn shutdown(&mut self) -> ffi::Shutdown {
        self.cancelled.clear();
        ffi::Shutdown {
            pending: self.pending.drain(..).collect(),
            workers: std::mem::take(&mut self.workers).into_keys().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enqueue(scheduler: &mut Scheduler) -> (usize, ffi::Submission) {
        let job = scheduler.reserve_job();
        (job, scheduler.submit(job))
    }

    #[test]
    fn fifo_skips_cancelled_jobs_and_keeps_running_worker_busy() {
        let mut scheduler = new_scheduler(1);
        let (running, first) = enqueue(&mut scheduler);
        let (cancelled, queued) = enqueue(&mut scheduler);
        let (last, _) = enqueue(&mut scheduler);
        assert!(matches!(first.kind, ffi::SubmitKind::Dispatch));
        assert!(matches!(queued.kind, ffi::SubmitKind::Queue));
        scheduler.cancel(running);
        scheduler.cancel(cancelled);
        assert!(!scheduler.should_deliver(running));
        let discard = scheduler.worker_ready(0, true);
        assert!(matches!(discard.kind, ffi::CompletionKind::Discard));
        assert_eq!(discard.job, cancelled);
        let (reentrant, submission) = enqueue(&mut scheduler);
        assert!(matches!(submission.kind, ffi::SubmitKind::Queue));
        assert_eq!(scheduler.take_next(0).job, last);
        assert_eq!(scheduler.worker_ready(0, true).job, reentrant);
        assert!(matches!(scheduler.worker_ready(0, true).kind, ffi::CompletionKind::Idle));
        assert!(!scheduler.should_deliver(last));
    }

    #[test]
    fn provisioning_failure_preserves_queue_and_new_demand_replaces_worker() {
        let mut scheduler = new_scheduler(2);
        enqueue(&mut scheduler);
        let (waiting, second) = enqueue(&mut scheduler);
        assert!(matches!(second.kind, ffi::SubmitKind::Provision));
        assert_eq!(second.thread_number, 1);
        let (later, full) = enqueue(&mut scheduler);
        assert!(matches!(full.kind, ffi::SubmitKind::Queue));
        assert!(matches!(
            scheduler.worker_ready(second.worker, false).kind,
            ffi::CompletionKind::Retire
        ));
        let (latest, replacement) = enqueue(&mut scheduler);
        assert!(matches!(replacement.kind, ffi::SubmitKind::Provision));
        assert_eq!(replacement.thread_number, 2);
        assert_eq!(scheduler.worker_ready(replacement.worker, true).job, waiting);
        assert_eq!(scheduler.worker_ready(0, true).job, later);
        assert_eq!(scheduler.worker_ready(replacement.worker, true).job, latest);
    }

    #[test]
    fn idle_selection_uses_creation_order_and_shutdown_drains_all_states() {
        let mut scheduler = new_scheduler(3);
        enqueue(&mut scheduler);
        let (_, second) = enqueue(&mut scheduler);
        let (_, third) = enqueue(&mut scheduler);
        scheduler.worker_ready(second.worker, true);
        scheduler.worker_ready(second.worker, true);
        scheduler.worker_ready(0, true);
        scheduler.worker_ready(0, true);
        assert_eq!(enqueue(&mut scheduler).1.worker, 0);
        assert_eq!(enqueue(&mut scheduler).1.worker, second.worker);
        let (pending, _) = enqueue(&mut scheduler);
        scheduler.cancel(pending);
        let shutdown = scheduler.shutdown();
        assert_eq!(shutdown.pending, [pending]);
        assert_eq!(shutdown.workers, [0, second.worker, third.worker]);
        assert!(!scheduler.should_deliver(pending));
    }
}
