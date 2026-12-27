// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::{BTreeMap, VecDeque};

#[cxx::bridge(namespace = "net::dns_result_policy")]
mod ffi {
    #[derive(PartialEq, Eq)]
    enum AnswerError {
        Ok,
        MalformedCname,
        NameMismatch,
        BadAliasChain,
    }

    struct ValidatedNames {
        error: AnswerError,
        alias_order: Vec<usize>,
        final_name: Vec<u8>,
    }

    struct Ttl {
        present: bool,
        seconds: u32,
    }

    struct DataRecord<'a> {
        owner: &'a [u8],
        ttl: u32,
        has_payload: bool,
    }

    struct DataSelection {
        ttl: Ttl,
        records: Vec<usize>,
    }

    struct HttpsRecord<'a> {
        ttl: u32,
        alias: bool,
        compatible: bool,
        owner: &'a [u8],
        target: &'a [u8],
        has_port: bool,
        port: u16,
        default_alpn: bool,
        has_alpns: bool,
        has_default_alpn_id: bool,
    }

    struct HttpsService {
        index: usize,
        append_default_alpn: bool,
    }

    struct HttpsSelection {
        ttl: Ttl,
        services: Vec<HttpsService>,
    }

    struct SrvTarget {
        priority: u16,
        weight: u16,
    }

    extern "Rust" {
        type AliasChain;
        fn new_alias_chain() -> Box<AliasChain>;
        fn insert(
            self: &mut AliasChain,
            owner: &[u8],
            target: &[u8],
            target_valid: bool,
            index: usize,
        ) -> bool;
        fn validate(self: &AliasChain, query: &[u8], records: &[DataRecord<'_>]) -> ValidatedNames;

        fn negative_ttl(rcode: u8, has_data: bool, soa_ttls: &[u32]) -> Ttl;
        fn select_data(records: &[DataRecord<'_>]) -> DataSelection;
        fn select_https(
            records: &[HttpsRecord<'_>],
            original_name: &[u8],
            request_port: u16,
        ) -> HttpsSelection;

        type SrvOrdering;
        fn order_srv(targets: &[SrvTarget]) -> Box<SrvOrdering>;
        fn draw_bound(self: &SrvOrdering) -> u32;
        fn pick(self: &mut SrvOrdering, draw: u32) -> u32;
        fn finish_srv(ordering: Box<SrvOrdering>) -> Vec<usize>;
    }
}

use ffi::{AnswerError, DataRecord, DataSelection, HttpsRecord, HttpsSelection, HttpsService};
use ffi::{SrvTarget, Ttl, ValidatedNames};

struct Alias {
    index: usize,
    target: Vec<u8>,
    target_valid: bool,
}

// The native DomainNameComparator orders byte strings by ASCII-folded bytes.
struct AliasChain(BTreeMap<Vec<u8>, Alias>);

fn new_alias_chain() -> Box<AliasChain> {
    Box::new(AliasChain(BTreeMap::new()))
}

impl AliasChain {
    fn insert(&mut self, owner: &[u8], target: &[u8], target_valid: bool, index: usize) -> bool {
        use std::collections::btree_map::Entry;

        let Entry::Vacant(entry) = self.0.entry(owner.to_ascii_lowercase()) else {
            return false;
        };
        entry.insert(Alias { index, target: target.to_vec(), target_valid });
        true
    }

    fn validate(&self, query: &[u8], records: &[DataRecord<'_>]) -> ValidatedNames {
        let error =
            |error| ValidatedNames { error, alias_order: Vec::new(), final_name: Vec::new() };
        let mut final_name = query;
        let mut followed = 0;
        // Every alias must be reachable exactly once from the query name.
        while let Some(alias) = self.0.get(&final_name.to_ascii_lowercase()) {
            if followed == self.0.len() {
                return error(AnswerError::BadAliasChain);
            }
            if !alias.target_valid {
                return error(AnswerError::MalformedCname);
            }
            followed += 1;
            final_name = &alias.target;
        }
        if followed != self.0.len() {
            return error(AnswerError::BadAliasChain);
        }
        if records.iter().any(|record| !final_name.eq_ignore_ascii_case(record.owner)) {
            return error(AnswerError::NameMismatch);
        }
        ValidatedNames {
            error: AnswerError::Ok,
            alias_order: self.0.values().map(|alias| alias.index).collect(),
            final_name: final_name.to_vec(),
        }
    }
}

fn ttl(seconds: Option<u32>) -> Ttl {
    Ttl { present: seconds.is_some(), seconds: seconds.unwrap_or_default() }
}

fn include_ttl(minimum: &mut Option<u32>, seconds: u32) {
    *minimum = Some(minimum.map_or(seconds, |previous| previous.min(seconds)));
}

fn negative_ttl(rcode: u8, has_data: bool, soa_ttls: &[u32]) -> Ttl {
    const NOERROR: u8 = 0;
    const NXDOMAIN: u8 = 3;
    // NXDOMAIN with data is treated as a positive response. For NXDOMAIN or
    // NODATA without data, the SOA TTL determines whether to cache an error at
    // the final alias name (RFC 2308, RFC 6604 and RFC 8020).
    ttl(if !has_data && matches!(rcode, NOERROR | NXDOMAIN) {
        soa_ttls.iter().copied().min()
    } else {
        None
    })
}

fn select_data(records: &[DataRecord<'_>]) -> DataSelection {
    let mut minimum = None;
    let mut selected = Vec::new();
    for (index, record) in records.iter().enumerate() {
        if record.has_payload {
            selected.push(index);
            include_ttl(&mut minimum, record.ttl);
        }
    }
    DataSelection { ttl: ttl(minimum), records: selected }
}

fn select_https(
    records: &[HttpsRecord<'_>],
    original_name: &[u8],
    request_port: u16,
) -> HttpsSelection {
    let mut services = Vec::new();
    let mut alias_found = false;
    let mut default_alpn_found = false;
    let mut compatible_ttl = None;
    let mut service_ttl = None;
    for (index, record) in records.iter().enumerate() {
        if !record.alias && !record.compatible {
            continue;
        }
        include_ttl(&mut compatible_ttl, record.ttl);
        if record.alias {
            alias_found = true;
            continue;
        }

        // Follow-up queries and port redirects are unsupported. An endpoint
        // also needs at least one ALPN, including the default when permitted.
        if !(record.target.eq_ignore_ascii_case(original_name)
            || record.target.eq_ignore_ascii_case(record.owner))
            || (record.has_port && record.port != request_port)
            || (!record.default_alpn && !record.has_alpns)
        {
            continue;
        }
        services.push(HttpsService {
            index,
            append_default_alpn: record.default_alpn && !record.has_default_alpn_id,
        });
        default_alpn_found |= record.default_alpn;
        include_ttl(&mut service_ttl, record.ttl);
    }

    // Alias form overrides service form even though it produces no endpoints.
    // RFC 9460 also requires at least one usable service allowing default ALPN.
    if alias_found || !default_alpn_found {
        services.clear();
    }
    // An empty selection with a TTL records receipt of compatible HTTPS data.
    let ttl = ttl(if services.is_empty() { compatible_ttl } else { service_ttl });
    HttpsSelection { ttl, services }
}

struct WeightedTarget {
    index: usize,
    weight: u32,
}

struct SrvOrdering {
    groups: std::collections::btree_map::IntoValues<u16, VecDeque<WeightedTarget>>,
    active: VecDeque<WeightedTarget>,
    bound: u32,
    selected: Vec<usize>,
}

fn order_srv(targets: &[SrvTarget]) -> Box<SrvOrdering> {
    let mut groups = BTreeMap::<_, VecDeque<_>>::new();
    for (index, target) in targets.iter().enumerate() {
        groups
            .entry(target.priority)
            .or_default()
            .push_back(WeightedTarget { index, weight: u32::from(target.weight) });
    }
    let mut ordering = Box::new(SrvOrdering {
        groups: groups.into_values(),
        active: VecDeque::new(),
        bound: 0,
        selected: Vec::with_capacity(targets.len()),
    });
    ordering.advance();
    ordering
}

impl SrvOrdering {
    fn advance(&mut self) {
        if let Some(last) = self.active.pop_front() {
            self.selected.push(last.index);
        }
        self.bound = 0;
        for mut group in self.groups.by_ref() {
            if group.len() == 1 {
                self.selected.push(group.pop_front().unwrap().index);
                continue;
            }
            // RFC 2782 draws from [0, total weight], inclusive. DNS answer
            // count and individual weights are both bounded by UINT16_MAX.
            self.bound = group.iter().try_fold(1u32, |sum, t| sum.checked_add(t.weight)).unwrap();
            self.active = group;
            break;
        }
    }

    fn draw_bound(&self) -> u32 {
        self.bound
    }

    fn pick(&mut self, mut draw: u32) -> u32 {
        assert!(draw < self.bound);
        let index = self
            .active
            .iter()
            .position(|target| {
                if draw <= target.weight {
                    // Zero picks the first target even when its weight is zero.
                    true
                } else {
                    draw -= target.weight;
                    false
                }
            })
            .unwrap();
        let target = self.active.remove(index).unwrap();
        self.bound -= target.weight;
        self.selected.push(target.index);
        if self.active.len() == 1 {
            self.advance();
        }
        self.bound
    }
}

fn finish_srv(ordering: Box<SrvOrdering>) -> Vec<usize> {
    assert_eq!(ordering.draw_bound(), 0);
    ordering.selected
}

#[cfg(test)]
#[path = "dns_network_answer.rs"]
mod tests;
