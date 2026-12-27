// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Per-destination endpoint history and Happy Eyeballs fallback selection.
//! Addresses are copied as fixed-size bytes. No address or collection borrowed
//! from a resolver is retained across calls to the attempt manager.

use std::collections::BTreeMap;

#[cxx::bridge(namespace = "net::stream_pool")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum EndpointState {
        Failed = 0,
        SlowAttempting = 1,
        SlowSucceeded = 2,
        Fresh = 3,
    }

    struct Endpoint<'a> {
        address: &'a [u8],
        port: u16,
        has_scope: bool,
        scope: u32,
    }

    struct EndpointInfo {
        address: [u8; 16],
        length: usize,
        port: u16,
        has_scope: bool,
        scope: u32,
        state: EndpointState,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Choice {
        Use,
        Skip,
        CheckAttempting,
        CheckSucceeded,
    }

    struct Scan {
        prefer_ipv6: bool,
        best: EndpointState,
    }

    extern "Rust" {
        type EndpointHistory;
        fn new_history() -> Box<EndpointHistory>;
        fn state_of(self: &EndpointHistory, endpoint: &Endpoint) -> EndpointState;
        fn mark_slow(self: &mut EndpointHistory, endpoint: &Endpoint);
        fn slow_success(self: &mut EndpointHistory, endpoint: &Endpoint) -> bool;
        fn mark_failed(self: &mut EndpointHistory, endpoint: &Endpoint);
        fn forget_pending(self: &mut EndpointHistory);
        fn entries(self: &EndpointHistory) -> Vec<EndpointInfo>;
        fn begin_scan(self: &EndpointHistory) -> Scan;
        fn consider(self: &EndpointHistory, scan: &Scan, endpoint: &Endpoint) -> Choice;
        fn accept_slow(self: &mut Scan, choice: Choice, enough_attempts: bool) -> bool;
    }
}

use ffi::{Choice, Endpoint, EndpointInfo, EndpointState, Scan};

// IPEndPoint orders IPv4 before IPv6, then by network bytes, port and
// optional scope ID. Keep absent scope distinct from a present zero ID.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    length: usize,
    address: [u8; 16],
    port: u16,
    scope: Option<u32>,
}

impl From<&Endpoint<'_>> for Key {
    fn from(ep: &Endpoint<'_>) -> Self {
        let mut address = [0; 16];
        // The native address comes from IPAddressBytes, whose capacity is 16.
        let length = ep.address.len();
        address[..length].copy_from_slice(ep.address);
        Self { length, address, port: ep.port, scope: ep.has_scope.then_some(ep.scope) }
    }
}

struct EndpointHistory {
    states: BTreeMap<Key, EndpointState>,
    prefer_ipv6: bool,
}

fn new_history() -> Box<EndpointHistory> {
    Box::new(EndpointHistory { states: BTreeMap::new(), prefer_ipv6: true })
}

impl EndpointHistory {
    fn state_of(&self, ep: &Endpoint<'_>) -> EndpointState {
        self.states.get(&Key::from(ep)).copied().unwrap_or(EndpointState::Fresh)
    }

    fn mark_slow(&mut self, ep: &Endpoint<'_>) {
        // A second slow signal changes the next family to try, but must not
        // downgrade a previously successful endpoint or resurrect a failure.
        self.states.entry(Key::from(ep)).or_insert(EndpointState::SlowAttempting);
        self.prefer_ipv6 = ep.address.len() != 16;
    }

    fn slow_success(&mut self, ep: &Endpoint<'_>) -> bool {
        let Some(state) = self.states.get_mut(&Key::from(ep)) else {
            return false;
        };
        *state = EndpointState::SlowSucceeded;
        true
    }

    fn mark_failed(&mut self, ep: &Endpoint<'_>) {
        self.states.insert(Key::from(ep), EndpointState::Failed);
    }

    fn forget_pending(&mut self) {
        self.states.retain(|_, state| *state != EndpointState::SlowAttempting);
    }

    fn entries(&self) -> Vec<EndpointInfo> {
        self.states
            .iter()
            .map(|(key, state)| EndpointInfo {
                address: key.address,
                length: key.length,
                port: key.port,
                has_scope: key.scope.is_some(),
                scope: key.scope.unwrap_or_default(),
                state: *state,
            })
            .collect()
    }

    fn begin_scan(&self) -> Scan {
        Scan { prefer_ipv6: self.prefer_ipv6, best: EndpointState::Fresh }
    }

    fn consider(&self, scan: &Scan, ep: &Endpoint<'_>) -> Choice {
        // A fast or untried endpoint wins immediately, even in the second
        // family. Consult in-flight counts only for a potential improvement.
        match self.state_of(ep) {
            EndpointState::Fresh => Choice::Use,
            EndpointState::SlowAttempting if scan.best == EndpointState::Fresh => {
                Choice::CheckAttempting
            }
            EndpointState::SlowSucceeded if scan.best != EndpointState::SlowSucceeded => {
                Choice::CheckSucceeded
            }
            _ => Choice::Skip,
        }
    }
}

impl Scan {
    fn accept_slow(&mut self, choice: Choice, enough_attempts: bool) -> bool {
        if enough_attempts {
            return false;
        }
        self.best = match choice {
            Choice::CheckAttempting => EndpointState::SlowAttempting,
            Choice::CheckSucceeded => EndpointState::SlowSucceeded,
            _ => return false,
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn endpoint(address: &[u8], port: u16, scope: Option<u32>) -> Endpoint<'_> {
        Endpoint { address, port, has_scope: scope.is_some(), scope: scope.unwrap_or_default() }
    }

    #[test]
    fn history_preserves_scope_port_and_native_order() {
        let mut history = new_history();
        let scoped = endpoint(&[0xfe; 16], 443, Some(4));
        let peer = endpoint(&[0xfe; 16], 443, None);
        let zero = endpoint(&[0xfe; 16], 443, Some(0));
        let v4 = endpoint(&[255; 4], 8443, None);
        assert!(history.begin_scan().prefer_ipv6);
        assert!(!history.slow_success(&scoped));
        history.mark_slow(&scoped);
        assert!(!history.begin_scan().prefer_ipv6);
        assert!(history.slow_success(&scoped));
        history.mark_failed(&peer);
        history.mark_slow(&peer);
        history.mark_slow(&zero);
        history.mark_slow(&scoped);
        history.mark_failed(&v4);
        assert_eq!(history.state_of(&scoped), EndpointState::SlowSucceeded);
        assert_eq!(history.state_of(&peer), EndpointState::Failed);
        assert_eq!(history.state_of(&zero), EndpointState::SlowAttempting);
        assert_eq!(history.state_of(&endpoint(&[0xfe; 16], 8443, Some(4))), EndpointState::Fresh);
        let entries = history.entries();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].length, 4);
        assert!(!entries[1].has_scope);
        assert!(entries[2].has_scope);
        assert_eq!(entries[2].scope, 0);
        assert_eq!(entries[3].scope, 4);
        history.forget_pending();
        assert_eq!(history.entries().len(), 3);
        assert_eq!(history.state_of(&zero), EndpointState::Fresh);
        history.mark_slow(&v4);
        assert!(history.begin_scan().prefer_ipv6);
        assert_eq!(history.state_of(&v4), EndpointState::Failed);
    }

    #[test]
    fn skip_saturated_fallback_and_never_query_a_weaker_alternative() {
        let mut history = new_history();
        let pending = endpoint(&[1; 16], 443, None);
        let success = endpoint(&[2; 4], 443, None);
        let fresh = endpoint(&[3; 4], 443, None);
        history.mark_slow(&pending);
        history.mark_slow(&success);
        assert!(history.slow_success(&success));
        let mut scan = history.begin_scan();
        let choice = history.consider(&scan, &pending);
        assert_eq!(choice, Choice::CheckAttempting);
        assert!(!scan.accept_slow(choice, true));
        assert_eq!(history.consider(&scan, &pending), Choice::CheckAttempting);
        assert!(scan.accept_slow(choice, false));
        assert_eq!(history.consider(&scan, &pending), Choice::Skip);
        let choice = history.consider(&scan, &success);
        assert_eq!(choice, Choice::CheckSucceeded);
        assert!(scan.accept_slow(choice, false));
        assert_eq!(history.consider(&scan, &pending), Choice::Skip);
        assert_eq!(history.consider(&scan, &success), Choice::Skip);
        assert_eq!(history.consider(&scan, &fresh), Choice::Use);
    }
}
