// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::{cmp::Reverse, collections::BTreeMap};

#[cxx::bridge(namespace = "net::dns_service_endpoints")]
mod ffi {
    enum Query {
        A,
        Aaaa,
        Https,
        Other,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Publish {
        None,
        Notify,
        Update,
    }

    struct TransactionPlan {
        start_timer: bool,
        stop_timer: bool,
        publish: Publish,
    }

    struct Ipv4 {
        bytes: [u8; 4],
    }
    struct Ipv6 {
        bytes: [u8; 16],
    }

    struct Endpoint {
        ipv4: Vec<Ipv4>,
        ipv6: Vec<Ipv6>,
        metadata: usize,
        ipv4_hint: bool,
        ipv6_hint: bool,
    }

    extern "Rust" {
        type Results;
        fn new_results(a: bool, aaaa: bool, https: bool) -> Box<Results>;
        fn begin(self: &mut Results, query: Query, timer_stopped: bool);
        fn address(self: &mut Results, domain: &[u8], address: &[u8], hint: bool);
        fn metadata(self: &mut Results, domain: &[u8], priority: u16, id: usize, nonempty: bool);
        fn name_not_resolved(self: &mut Results);
        fn finish(self: &Results, timer_running: bool, published: bool) -> TransactionPlan;
        fn timeout(self: &mut Results);
        fn metadata_received(self: &Results) -> bool;
        fn metadata_ready(self: &Results) -> bool;
        fn ipv4_hints_usable(self: &Results) -> bool;
        fn ipv6_hints_usable(self: &Results) -> bool;
        fn endpoints(self: &Results) -> Vec<Endpoint>;
    }
}

use ffi::{Endpoint, Publish, Query, TransactionPlan};

#[derive(Default)]
struct Domain {
    ipv4: Vec<[u8; 4]>,
    ipv6: Vec<[u8; 16]>,
    ipv4_hints: Vec<[u8; 4]>,
    ipv6_hints: Vec<[u8; 16]>,
    metadata: BTreeMap<u16, Vec<(usize, bool)>>,
}

struct Results {
    domains: BTreeMap<Vec<u8>, Domain>,
    expect_a: bool,
    expect_aaaa: bool,
    expect_https: bool,
    a_received: bool,
    aaaa_received: bool,
    https_received: bool,
    timed_out: bool,
    query: Query,
    update: bool,
    new_ipv4_hint: bool,
    new_ipv6_hint: bool,
}

fn new_results(a: bool, aaaa: bool, https: bool) -> Box<Results> {
    Box::new(Results {
        domains: BTreeMap::new(),
        expect_a: a,
        expect_aaaa: aaaa,
        expect_https: https,
        a_received: false,
        aaaa_received: false,
        https_received: false,
        timed_out: false,
        query: Query::Other,
        update: false,
        new_ipv4_hint: false,
        new_ipv6_hint: false,
    })
}

impl Results {
    fn begin(&mut self, query: Query, timer_stopped: bool) {
        self.query = query;
        self.update = false;
        self.new_ipv4_hint = false;
        self.new_ipv6_hint = false;
        match query {
            Query::Https => {
                assert!(!self.https_received);
                self.https_received = true;
            }
            Query::A => {
                self.a_received = true;
                for domain in self.domains.values_mut() {
                    self.update |= !domain.ipv4_hints.is_empty();
                    domain.ipv4_hints.clear();
                }
            }
            Query::Aaaa => {
                self.aaaa_received = true;
                for domain in self.domains.values_mut() {
                    self.update |= !domain.ipv6_hints.is_empty();
                    domain.ipv6_hints.clear();
                }
                self.update |= timer_stopped && self.has_ipv4();
            }
            _ => {}
        }
    }

    fn address(&mut self, domain: &[u8], address: &[u8], hint: bool) {
        let v4_usable = self.ipv4_hints_usable();
        let v6_usable = self.ipv6_hints_usable();
        let entry = self.domains.entry(domain.to_vec()).or_default();
        match (address.len(), hint) {
            (4, false) => entry.ipv4.push(address.try_into().unwrap()),
            (16, false) => entry.ipv6.push(address.try_into().unwrap()),
            (4, true) if v4_usable => {
                let address = address.try_into().unwrap();
                if !entry.ipv4_hints.contains(&address) {
                    entry.ipv4_hints.push(address);
                    self.new_ipv4_hint = true;
                }
            }
            (16, true) if v6_usable => {
                let address = address.try_into().unwrap();
                if !entry.ipv6_hints.contains(&address) {
                    entry.ipv6_hints.push(address);
                    self.new_ipv6_hint = true;
                }
            }
            (4 | 16, true) => {}
            _ => unreachable!("invalid DNS address family"),
        }
        self.update |= !hint;
    }

    fn metadata(&mut self, domain: &[u8], priority: u16, id: usize, nonempty: bool) {
        self.domains
            .entry(domain.to_vec())
            .or_default()
            .metadata
            .entry(priority)
            .or_default()
            .push((id, nonempty));
        self.update = true;
    }

    fn metadata_received(&self) -> bool {
        self.https_received
    }

    fn metadata_ready(&self) -> bool {
        !self.expect_https || self.https_received
    }

    fn ipv4_hints_usable(&self) -> bool {
        self.expect_a && !self.a_received
    }

    fn ipv6_hints_usable(&self) -> bool {
        self.expect_aaaa && !self.aaaa_received
    }

    fn has_ipv4(&self) -> bool {
        self.domains.values().any(|entry| {
            !entry.ipv4.is_empty() || (self.ipv4_hints_usable() && !entry.ipv4_hints.is_empty())
        })
    }

    fn name_not_resolved(&mut self) {
        self.update |= matches!(self.query, Query::Aaaa) && self.has_ipv4();
    }

    fn finish(&self, timer_running: bool, published: bool) -> TransactionPlan {
        let update = self.update || self.new_ipv4_hint || self.new_ipv6_hint;
        if self.expect_aaaa && !self.aaaa_received && !self.timed_out {
            if update
                && self.ipv6_hints_usable()
                && self.domains.values().any(|entry| !entry.ipv6_hints.is_empty())
            {
                return TransactionPlan {
                    start_timer: false,
                    stop_timer: true,
                    publish: Publish::Update,
                };
            }
            let a = matches!(self.query, Query::A);
            let has_ipv4 = self.has_ipv4();
            let start_timer = ((a && update && has_ipv4) || self.new_ipv4_hint) && !timer_running;
            let stop_timer = a && !has_ipv4;
            return TransactionPlan {
                start_timer,
                stop_timer,
                publish: if stop_timer && update { Publish::Update } else { Publish::None },
            };
        }
        let publish = if update {
            Publish::Update
        } else if matches!(self.query, Query::Https) && published {
            Publish::Notify
        } else {
            Publish::None
        };
        TransactionPlan { start_timer: false, stop_timer: false, publish }
    }

    fn timeout(&mut self) {
        assert!(!self.aaaa_received && !self.timed_out);
        self.timed_out = true;
    }

    fn endpoints(&self) -> Vec<Endpoint> {
        let mut endpoints = Vec::new();
        for entry in self.domains.values() {
            let ipv4_hint =
                self.ipv4_hints_usable() && entry.ipv4.is_empty() && !entry.ipv4_hints.is_empty();
            let ipv6_hint =
                self.ipv6_hints_usable() && entry.ipv6.is_empty() && !entry.ipv6_hints.is_empty();
            let v4 = if ipv4_hint { &entry.ipv4_hints } else { &entry.ipv4 };
            let v6 = if ipv6_hint { &entry.ipv6_hints } else { &entry.ipv6 };
            if !v4.is_empty() || !v6.is_empty() {
                for &(id, nonempty) in entry.metadata.values().flatten() {
                    endpoints.push((
                        nonempty,
                        Endpoint {
                            ipv4: v4.iter().map(|&bytes| ffi::Ipv4 { bytes }).collect(),
                            ipv6: v6.iter().map(|&bytes| ffi::Ipv6 { bytes }).collect(),
                            metadata: id,
                            ipv4_hint,
                            ipv6_hint,
                        },
                    ));
                }
            }
            if !entry.ipv4.is_empty() || !entry.ipv6.is_empty() {
                endpoints.push((
                    false,
                    Endpoint {
                        ipv4: entry.ipv4.iter().map(|&bytes| ffi::Ipv4 { bytes }).collect(),
                        ipv6: entry.ipv6.iter().map(|&bytes| ffi::Ipv6 { bytes }).collect(),
                        metadata: 0,
                        ipv4_hint: false,
                        ipv6_hint: false,
                    },
                ));
            }
        }
        endpoints
            .sort_by_key(|(metadata, endpoint)| Reverse((*metadata, !endpoint.ipv6.is_empty())));
        endpoints.into_iter().map(|(_, endpoint)| endpoint).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_publish_early_and_nodata_removes_them() {
        let mut results = new_results(true, true, true);
        results.begin(Query::Https, false);
        results.metadata(b"target", 2, 1, true);
        results.address(b"target", &[127, 0, 0, 1], true);
        results.address(b"target", &[1; 16], true);
        results.address(b"target", &[1; 16], true);
        let plan = results.finish(true, false);
        assert!(plan.stop_timer);
        assert_eq!(plan.publish, Publish::Update);
        let endpoints = results.endpoints();
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].ipv6.len(), 1);
        assert!(endpoints[0].ipv4_hint);

        results.begin(Query::A, false);
        assert_eq!(results.finish(false, true).publish, Publish::Update);
        assert!(results.endpoints()[0].ipv4.is_empty());

        results.begin(Query::Aaaa, false);
        assert_eq!(results.finish(false, true).publish, Publish::Update);
        assert!(results.endpoints().is_empty());
    }

    #[test]
    fn timer_and_replacement_preserve_address_and_metadata_order() {
        let mut results = new_results(true, true, true);
        results.begin(Query::A, false);
        results.address(b"target", &[1, 2, 3, 4], false);
        results.address(b"target", &[5, 6, 7, 8], false);
        assert!(results.finish(false, false).start_timer);
        results.timeout();

        results.begin(Query::Https, false);
        results.metadata(b"target", 4, 1, true);
        results.metadata(b"target", 1, 2, true);
        results.metadata(b"target", 1, 3, true);
        assert_eq!(results.finish(false, true).publish, Publish::Update);
        let endpoints = results.endpoints();
        let indices: Vec<_> = endpoints.iter().map(|endpoint| endpoint.metadata).collect();
        assert_eq!(indices, [2, 3, 1, 0]);
        assert_eq!(endpoints[0].ipv4[0].bytes, [1, 2, 3, 4]);
        assert_eq!(endpoints[0].ipv4[1].bytes, [5, 6, 7, 8]);
    }
}
