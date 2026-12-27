// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Per-request proxy override rule selection. Chromium performs DNS, URL
//! matching and logging. Only the canonical host tuple and the presence of
//! addresses affect a condition. Neither callbacks nor rule storage cross FFI.

use std::collections::{HashMap, VecDeque, hash_map::Entry};

#[cxx::bridge(namespace = "net::proxy_override")]
mod ffi {
    struct Host<'a> {
        scheme: &'a [u8],
        host: &'a [u8],
        port: u16,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Action {
        Pending,
        Apply,
        Fallback,
    }

    struct Selection {
        action: Action,
        index: usize,
    }

    extern "Rust" {
        type Request;
        fn new_request() -> Box<Request>;
        fn begin_rule(self: &mut Request, index: usize);
        fn add_condition(
            self: &mut Request,
            host: Host,
            expect_resolved: bool,
            cached: bool,
            resolved: bool,
        ) -> bool;
        fn receive(self: &mut Request, host: Host, resolved: bool) -> bool;
        fn select(self: &mut Request) -> Selection;
        fn evaluating(self: &Request) -> bool;
        fn bypass_on_resume(self: &Request) -> bool;
        fn finish_probes(self: &mut Request, empty: bool);
        fn cancel_resolver(self: &mut Request);
        fn reset(self: &mut Request);
    }
}

// SchemeHostPort equality includes all three components, even when a scheme
// has no default port and its serialized rendering would omit the port.
#[derive(PartialEq, Eq, Hash)]
struct Host {
    scheme: Box<[u8]>,
    host: Box<[u8]>,
    port: u16,
}

impl From<ffi::Host<'_>> for Host {
    fn from(host: ffi::Host<'_>) -> Self {
        Self { scheme: host.scheme.into(), host: host.host.into(), port: host.port }
    }
}

struct Rule {
    index: usize,
    conditions: Vec<(usize, bool)>,
}

#[derive(Default)]
pub struct Request {
    rules: VecDeque<Rule>,
    hosts: HashMap<Host, usize>,
    answers: Vec<Option<bool>>,
    evaluated: bool,
}

fn new_request() -> Box<Request> {
    Box::default()
}

impl Request {
    fn begin_rule(&mut self, index: usize) {
        self.rules.push_back(Rule { index, conditions: Vec::new() });
    }

    fn probe(&mut self, host: ffi::Host<'_>) -> usize {
        match self.hosts.entry(host.into()) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                let index = self.answers.len();
                self.answers.push(None);
                entry.insert(index);
                index
            }
        }
    }

    fn add_condition(
        &mut self,
        host: ffi::Host<'_>,
        expect_resolved: bool,
        cached: bool,
        resolved: bool,
    ) -> bool {
        // A synchronous mismatch skips the rest of this rule. As in Start(),
        // a rejected answer does not populate the shared result cache.
        if cached && expect_resolved != resolved {
            self.rules.pop_back();
            return false;
        }
        let id = self.probe(host);
        if cached {
            self.answers[id].get_or_insert(resolved);
        }
        self.rules
            .back_mut()
            .expect("begin_rule precedes conditions")
            .conditions
            .push((id, expect_resolved));
        true
    }

    fn receive(&mut self, host: ffi::Host<'_>, resolved: bool) -> bool {
        if !self.evaluating() {
            return false;
        }
        let id = self.probe(host);
        // Several conditions or rules can share a host and register the same
        // listener. Only the first answer is logged and advances evaluation.
        if self.answers[id].is_some() {
            return false;
        }
        self.answers[id] = Some(resolved);
        true
    }

    fn select(&mut self) -> ffi::Selection {
        while let Some(rule) = self.rules.front() {
            let mut matches = true;
            for &(id, expected) in &rule.conditions {
                // A rule already in flight must wait for every requested host,
                // even if an earlier answer ruled it out.
                let Some(actual) = self.answers[id] else {
                    return ffi::Selection { action: ffi::Action::Pending, index: 0 };
                };
                matches &= actual == expected;
            }
            if matches {
                return ffi::Selection { action: ffi::Action::Apply, index: rule.index };
            }
            self.rules.pop_front();
        }
        ffi::Selection { action: ffi::Action::Fallback, index: 0 }
    }

    fn evaluating(&self) -> bool {
        !self.rules.is_empty()
    }

    fn bypass_on_resume(&self) -> bool {
        self.evaluated
    }

    fn finish_probes(&mut self, empty: bool) {
        self.evaluated = empty;
        // A selected rule remains active until the native result is finalized.
        self.answers.fill(None);
    }

    fn cancel_resolver(&mut self) {
        self.evaluated = true;
    }

    fn reset(&mut self) {
        self.rules.clear();
        self.hosts.clear();
        self.answers.clear();
        self.evaluated = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffi::Action;

    fn host(name: &[u8]) -> ffi::Host<'_> {
        ffi::Host { scheme: b"https", host: name, port: 443 }
    }

    #[test]
    fn rejects_only_the_current_rule_on_cached_mismatch() {
        let mut r = new_request();
        r.begin_rule(0);
        assert!(r.add_condition(host(b"a"), true, false, false));
        r.begin_rule(1);
        assert!(!r.add_condition(host(b"a"), false, true, true));
        r.begin_rule(1);
        assert_eq!(r.select().action, Action::Pending);
        assert!(r.receive(host(b"a"), false));
        let next = r.select();
        assert_eq!(next.action, Action::Apply);
        assert_eq!(next.index, 1);
    }

    #[test]
    fn waits_for_all_outstanding_probes_and_preserves_rule_order() {
        for mask in 0u8..16 {
            for results in 0u8..4 {
                for reverse in [false, true] {
                    let mut r = new_request();
                    for i in 0..2 {
                        r.begin_rule(i);
                        for (j, name) in [b"a", b"b"].into_iter().enumerate() {
                            let expected = mask & (1 << (i * 2 + j)) != 0;
                            assert!(r.add_condition(host(name), expected, false, false));
                        }
                    }
                    let order = if reverse { [1, 0] } else { [0, 1] };
                    for id in order {
                        assert_eq!(r.select().action, Action::Pending);
                        let answer = results & (1 << id) != 0;
                        let name = [b"a", b"b"][id];
                        assert!(r.receive(host(name), answer));
                        assert!(!r.receive(host(name), !answer));
                    }
                    let selected = r.select();
                    let expected = (0..2).find(|&i| (mask >> (i * 2)) & 3 == results);
                    if let Some(index) = expected {
                        assert_eq!(selected.action, Action::Apply);
                        assert_eq!(selected.index, index);
                    } else {
                        assert_eq!(selected.action, Action::Fallback);
                        assert!(!r.evaluating());
                    }
                }
            }
        }
    }

    #[test]
    fn cached_results_alias_only_equal_scheme_host_port_tuples() {
        let mut r = new_request();
        r.begin_rule(0);
        assert!(r.add_condition(host(b"x"), true, true, true));
        assert!(r.add_condition(host(b"x"), true, false, false));
        let http = || ffi::Host { scheme: b"http", ..host(b"x") };
        let other_port = || ffi::Host { port: 8443, ..host(b"x") };
        assert!(r.add_condition(http(), false, false, false));
        assert!(r.add_condition(other_port(), true, false, false));
        assert!(!r.receive(host(b"x"), false));
        assert!(r.receive(http(), false));
        assert_eq!(r.select().action, Action::Pending);
        assert!(r.receive(other_port(), true));
        assert_eq!(r.select().action, Action::Apply);
        r.finish_probes(false);
        assert!(!r.bypass_on_resume());
        r.reset();
        assert!(!r.receive(host(b"x"), true));
    }

    #[test]
    fn empty_rule_and_dynamic_config_resume() {
        let mut r = new_request();
        r.begin_rule(0);
        assert_eq!(r.select().action, Action::Apply);
        r.reset();
        r.begin_rule(0);
        assert!(r.add_condition(host(b"x"), false, false, false));
        assert!(r.receive(host(b"x"), true));
        assert_eq!(r.select().action, Action::Fallback);
        r.finish_probes(true);
        assert!(r.bypass_on_resume());
        r.reset();
        assert!(!r.bypass_on_resume());
        r.cancel_resolver();
        assert!(r.bypass_on_resume());
        r.reset();
        assert!(!r.bypass_on_resume());
    }
}
