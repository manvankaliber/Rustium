// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::VecDeque;

#[cxx::bridge(namespace = "net::dns_manager_job")]
mod ffi {
    extern "Rust" {
        type JobState;
        fn new_job_state(levels: usize, initial: usize, tasks: &[u8]) -> Box<JobState>;
        fn add_request(self: &mut JobState, priority: usize);
        fn remove_request(self: &mut JobState, priority: usize);
        fn priority(self: &JobState) -> usize;
        fn request_count(self: &JobState) -> usize;
        fn occupied_slots(self: &JobState) -> i32;
        fn claim_slot(self: &mut JobState);
        fn release_slot(self: &mut JobState);
        fn clear_slots(self: &mut JobState);
        fn task_count(self: &JobState) -> usize;
        fn task_at(self: &JobState, index: usize) -> u8;
        fn contains_task(self: &JobState, task: u8) -> bool;
        fn pop_task(self: &mut JobState);
        fn remove_task(self: &mut JobState, index: usize);
        fn clear_tasks(self: &mut JobState);
    }
}

struct JobState {
    priority: usize,
    requests: usize,
    by_priority: Vec<usize>,
    slots: i32,
    tasks: VecDeque<u8>,
}

fn new_job_state(levels: usize, initial: usize, tasks: &[u8]) -> Box<JobState> {
    Box::new(JobState {
        priority: initial,
        requests: 0,
        by_priority: vec![0; levels],
        slots: 0,
        tasks: tasks.iter().copied().collect(),
    })
}

impl JobState {
    fn add_request(&mut self, priority: usize) {
        self.by_priority[priority] += 1;
        self.requests += 1;
        self.priority = self.priority.max(priority);
    }

    fn remove_request(&mut self, priority: usize) {
        assert!(self.by_priority[priority] > 0);
        self.by_priority[priority] -= 1;
        self.requests -= 1;
        self.priority = self.by_priority.iter().rposition(|&count| count != 0).unwrap_or(0);
    }

    fn priority(&self) -> usize {
        self.priority
    }
    fn request_count(&self) -> usize {
        self.requests
    }
    fn occupied_slots(&self) -> i32 {
        self.slots
    }
    fn claim_slot(&mut self) {
        self.slots += 1;
    }
    fn release_slot(&mut self) {
        assert!(self.slots > 0);
        self.slots -= 1;
    }
    fn clear_slots(&mut self) {
        self.slots = 0;
    }
    fn task_count(&self) -> usize {
        self.tasks.len()
    }
    fn task_at(&self, index: usize) -> u8 {
        self.tasks[index]
    }
    fn contains_task(&self, task: u8) -> bool {
        self.tasks.contains(&task)
    }
    fn pop_task(&mut self) {
        self.tasks.pop_front().expect("resolver task queue is empty");
    }
    fn remove_task(&mut self, index: usize) {
        self.tasks.remove(index).expect("resolver task index");
    }
    fn clear_tasks(&mut self) {
        self.tasks.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fallback_queue_and_dispatch_slots_are_independent_of_request_priority() {
        let mut job = new_job_state(6, 3, &[2, 1, 10, 0]);
        assert_eq!(job.priority(), 3);
        job.add_request(3);
        job.add_request(5);
        job.claim_slot();
        job.claim_slot();
        job.remove_request(5);
        assert_eq!(job.priority(), 3);
        assert_eq!(job.request_count(), 1);
        assert_eq!(job.occupied_slots(), 2);
        job.release_slot();
        job.pop_task();
        job.remove_task(0);
        job.remove_task(0);
        assert_eq!(job.task_count(), 1);
        assert_eq!(job.task_at(0), 0);
        job.remove_request(3);
        assert_eq!(job.priority(), 0);
        job.clear_slots();
        assert_eq!(job.occupied_slots(), 0);
    }
}
