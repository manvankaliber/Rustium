// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::{collections::VecDeque, cmp::max};

#[cxx::bridge(namespace = "net::dns_task_schedule")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum ErrorBehavior {
        Fail,
        AllowPartial,
        SynthesizeEmpty,
        FatalOrEmpty,
    }

    #[derive(Clone, Copy)]
    struct Transaction {
        query: u8,
        behavior: ErrorBehavior,
    }

    extern "Rust" {
        type Schedule;
        fn new_schedule() -> Box<Schedule>;
        fn populate(
            self: &mut Schedule,
            types: u64,
            https_required: bool,
            prioritize_https: bool,
            partial: bool,
        );
        fn take_next(self: &mut Schedule) -> Transaction;
        fn queued(self: &Schedule) -> Vec<u8>;
        fn queued_count(self: &Schedule) -> usize;
        fn active_count(self: &Schedule) -> usize;
        fn started(self: &Schedule) -> bool;
        fn activate(self: &mut Schedule, query: u8, behavior: ErrorBehavior);
        fn deactivate(self: &mut Schedule, query: u8);
        fn clear(self: &mut Schedule, preserve_queue: bool);
        fn discard_nonfatal(self: &mut Schedule) -> Vec<u8>;
        fn has_fatal(self: &Schedule) -> bool;
        fn has_types(self: &Schedule, types: u64) -> bool;
        fn supplemental_timeout(
            elapsed: i64,
            percent: i32,
            min: i64,
            max: i64,
            required: bool,
        ) -> i64;
    }
}

use ffi::{ErrorBehavior, Transaction};

const A: u8 = 1;
const AAAA: u8 = 2;
const HTTPS: u8 = 7;

#[derive(Default)]
struct Schedule {
    pending: VecDeque<Transaction>,
    active: [Option<ErrorBehavior>; 8],
    started: bool,
}

fn new_schedule() -> Box<Schedule> {
    Box::default()
}

impl Schedule {
    fn populate(
        &mut self,
        mut types: u64,
        https_required: bool,
        prioritize_https: bool,
        partial: bool,
    ) {
        assert!(self.pending.is_empty());
        if (https_required || prioritize_https) && types & (1 << HTTPS) != 0 {
            self.pending.push_back(Transaction {
                query: HTTPS,
                behavior: if https_required {
                    ErrorBehavior::FatalOrEmpty
                } else {
                    ErrorBehavior::SynthesizeEmpty
                },
            });
            types &= !(1 << HTTPS);
        }
        for query in [AAAA, A].into_iter().chain(3..=HTTPS) {
            if types & (1 << query) == 0 {
                continue;
            }
            let behavior = match query {
                HTTPS => ErrorBehavior::SynthesizeEmpty,
                A | AAAA if partial => ErrorBehavior::AllowPartial,
                _ => ErrorBehavior::Fail,
            };
            self.pending.push_back(Transaction { query, behavior });
        }
    }

    fn take_next(&mut self) -> Transaction {
        self.started = true;
        self.pending.pop_front().expect("no scheduled DNS transaction")
    }

    fn queued(&self) -> Vec<u8> {
        self.pending.iter().map(|spec| spec.query).collect()
    }
    fn queued_count(&self) -> usize {
        self.pending.len()
    }
    fn active_count(&self) -> usize {
        self.active.iter().flatten().count()
    }
    fn started(&self) -> bool {
        self.started
    }

    fn activate(&mut self, query: u8, behavior: ErrorBehavior) {
        assert!(self.active[usize::from(query)].replace(behavior).is_none());
    }

    fn deactivate(&mut self, query: u8) {
        assert!(self.active[usize::from(query)].take().is_some());
    }

    fn clear(&mut self, preserve_queue: bool) {
        if !preserve_queue {
            self.pending.clear();
        }
        self.active.fill(None);
    }

    fn discard_nonfatal(&mut self) -> Vec<u8> {
        self.pending.retain(|spec| spec.behavior == ErrorBehavior::FatalOrEmpty);
        let mut removed = Vec::new();
        for (query, active) in self.active.iter_mut().enumerate() {
            if active.is_some_and(|behavior| behavior != ErrorBehavior::FatalOrEmpty) {
                *active = None;
                removed.push(query as u8);
            }
        }
        removed
    }

    fn has_fatal(&self) -> bool {
        self.pending.iter().any(|spec| spec.behavior == ErrorBehavior::FatalOrEmpty)
            || self.active.contains(&Some(ErrorBehavior::FatalOrEmpty))
    }

    fn has_types(&self, types: u64) -> bool {
        self.pending.iter().any(|spec| types & (1 << spec.query) != 0)
            || self
                .active
                .iter()
                .enumerate()
                .any(|(query, active)| active.is_some() && types & (1 << query) != 0)
    }
}

fn supplemental_timeout(
    elapsed: i64,
    percent: i32,
    minimum: i64,
    maximum: i64,
    required: bool,
) -> i64 {
    if required {
        return 0;
    }
    if percent <= 0 {
        return max(minimum, maximum);
    }
    let product = elapsed.saturating_mul(i64::from(percent));
    // TimeDelta retains its infinite sentinels through division.
    let delay = if product == i64::MAX || product == i64::MIN { product } else { product / 100 };
    let mut timeout = delay.max(1000);
    if maximum != 0 {
        timeout = timeout.min(maximum);
    }
    if minimum != 0 {
        timeout = timeout.max(minimum);
    }
    timeout
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mandatory_https_survives_partial_failure_and_sort_lifecycle() {
        let mut schedule = new_schedule();
        schedule.populate((1 << A) | (1 << AAAA) | (1 << HTTPS), true, false, true);
        let first = schedule.take_next();
        assert_eq!(first.query, HTTPS);
        schedule.activate(first.query, first.behavior);
        let second = schedule.take_next();
        assert_eq!(second.query, AAAA);
        assert_eq!(second.behavior, ErrorBehavior::AllowPartial);
        schedule.activate(second.query, second.behavior);
        schedule.deactivate(second.query);
        schedule.activate(second.query, second.behavior);
        assert_eq!(schedule.discard_nonfatal(), [AAAA]);
        assert_eq!(schedule.queued_count(), 0);
        assert_eq!(schedule.active_count(), 1);
        assert!(schedule.has_fatal());
        assert!(!schedule.has_types((1 << A) | (1 << AAAA)));
        schedule.deactivate(HTTPS);
        assert!(!schedule.has_fatal());
    }

    #[test]
    fn timeout_respects_disabled_and_required_https() {
        assert_eq!(supplemental_timeout(2000, 50, 0, 900, false), 900);
        assert_eq!(supplemental_timeout(2000, 50, 1500, 900, false), 1500);
        assert_eq!(supplemental_timeout(2000, 0, 50, 100, false), 100);
        assert_eq!(supplemental_timeout(2000, 50, 50, 100, true), 0);
    }
}
