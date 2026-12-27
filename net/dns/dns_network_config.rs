// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::dns_config_publish")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum ReadAction {
        Wait,
        StopTimer,
        Publish,
        Withdraw,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum WorkerAction {
        Ignore,
        Start,
        Followup,
        Rerun,
        Finish,
    }

    extern "Rust" {
        type Worker;
        fn new_worker(max_retries: i32) -> Box<Worker>;
        fn cancelled(self: &Worker) -> bool;
        fn request(self: &mut Worker) -> WorkerAction;
        fn cancel(self: &mut Worker);
        fn worker_done(self: &mut Worker, followup_done: bool) -> WorkerAction;
        fn should_retry(self: &Worker, succeeded: bool, failures: i32) -> bool;

        type State;
        fn new_state() -> Box<State>;
        fn watcher_failed(self: &mut State, failed: bool);
        fn invalidated(self: &mut State, hosts: bool) -> bool;
        fn read(self: &mut State, hosts: bool, changed: bool) -> ReadAction;
        fn timeout(self: &mut State);
    }
}

use ffi::ReadAction;

struct State {
    have_config: bool,
    have_hosts: bool,
    need_update: bool,
    last_sent_empty: bool,
    watcher_failed: bool,
}

fn new_state() -> Box<State> {
    Box::new(State {
        have_config: false,
        have_hosts: false,
        need_update: false,
        last_sent_empty: true,
        watcher_failed: false,
    })
}

impl State {
    fn watcher_failed(&mut self, failed: bool) {
        self.watcher_failed = failed;
    }

    fn invalidated(&mut self, hosts: bool) -> bool {
        let ready = if hosts { &mut self.have_hosts } else { &mut self.have_config };
        std::mem::replace(ready, false) && !self.last_sent_empty
    }

    fn read(&mut self, hosts: bool, changed: bool) -> ReadAction {
        self.need_update |= changed;
        if hosts {
            self.have_hosts = true;
        } else {
            self.have_config = true;
        }
        if !(self.watcher_failed || (self.have_hosts && self.have_config)) {
            return ReadAction::Wait;
        }
        if !std::mem::replace(&mut self.need_update, false) {
            return ReadAction::StopTimer;
        }
        // Watch failures still count as a sent update in the debounce state.
        self.last_sent_empty = false;
        if self.watcher_failed {
            ReadAction::Withdraw
        } else {
            ReadAction::Publish
        }
    }

    fn timeout(&mut self) {
        assert!(!self.last_sent_empty);
        self.need_update = true;
        self.last_sent_empty = true;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Working,
    Pending,
    Cancelled,
}

struct Worker {
    phase: Phase,
    max_retries: i32,
}

fn new_worker(max_retries: i32) -> Box<Worker> {
    Box::new(Worker { phase: Phase::Idle, max_retries })
}

impl Worker {
    fn cancelled(&self) -> bool {
        self.phase == Phase::Cancelled
    }

    fn request(&mut self) -> ffi::WorkerAction {
        use ffi::WorkerAction;
        match self.phase {
            Phase::Idle => {
                self.phase = Phase::Working;
                WorkerAction::Start
            }
            Phase::Working => {
                self.phase = Phase::Pending;
                WorkerAction::Ignore
            }
            Phase::Pending | Phase::Cancelled => WorkerAction::Ignore,
        }
    }

    fn cancel(&mut self) {
        self.phase = Phase::Cancelled;
    }

    fn worker_done(&mut self, followup_done: bool) -> ffi::WorkerAction {
        use ffi::WorkerAction;
        match self.phase {
            Phase::Cancelled => WorkerAction::Ignore,
            Phase::Working if !followup_done => WorkerAction::Followup,
            Phase::Working => {
                self.phase = Phase::Idle;
                WorkerAction::Finish
            }
            Phase::Pending => {
                self.phase = Phase::Working;
                WorkerAction::Rerun
            }
            Phase::Idle => unreachable!("serial worker completed while idle"),
        }
    }

    fn should_retry(&self, succeeded: bool, failures: i32) -> bool {
        !self.cancelled() && !succeeded && failures < self.max_retries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unchanged_reads_republish_after_withdrawal() {
        let mut state = new_state();
        assert_eq!(state.read(false, true), ReadAction::Wait);
        assert_eq!(state.read(true, false), ReadAction::Publish);
        assert!(state.invalidated(false));
        assert!(state.invalidated(true));
        state.timeout();
        assert_eq!(state.read(true, false), ReadAction::Wait);
        assert_eq!(state.read(false, false), ReadAction::Publish);
        assert_eq!(state.read(false, false), ReadAction::StopTimer);
    }

    #[test]
    fn worker_coalesces_reruns_while_followup_is_pending() {
        use ffi::WorkerAction;
        let mut worker = new_worker(2);
        assert_eq!(worker.request(), WorkerAction::Start);
        assert_eq!(worker.worker_done(false), WorkerAction::Followup);
        assert_eq!(worker.request(), WorkerAction::Ignore);
        assert_eq!(worker.request(), WorkerAction::Ignore);
        assert_eq!(worker.worker_done(true), WorkerAction::Rerun);
        assert_eq!(worker.worker_done(false), WorkerAction::Followup);
        assert_eq!(worker.worker_done(true), WorkerAction::Finish);
        assert!(worker.should_retry(false, 1));
        assert!(!worker.should_retry(false, 2));
        worker.cancel();
        assert_eq!(worker.request(), WorkerAction::Ignore);
    }

    #[test]
    fn watcher_failure_withdraws_without_waiting_for_other_input() {
        let mut state = new_state();
        state.watcher_failed(true);
        assert_eq!(state.read(false, true), ReadAction::Withdraw);
        assert!(state.invalidated(false));
    }
}
