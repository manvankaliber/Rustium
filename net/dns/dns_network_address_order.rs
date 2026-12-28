// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::cmp::Reverse;

#[cxx::bridge(namespace = "net::dns_address_order")]
mod ffi {
    struct Policy {
        scope: u32,
        precedence: u32,
        label: u32,
    }

    struct Rank {
        scope_match: bool,
        deprecated: bool,
        home: bool,
        label_match: bool,
        precedence: u32,
        native: bool,
        scope: u32,
        family_size: usize,
        prefix: usize,
    }

    extern "Rust" {
        type ProbeBatch;
        fn new_probe_batch(expected: usize) -> Box<ProbeBatch>;
        fn record_socket_call(self: &mut ProbeBatch);
        fn complete_probe(self: &mut ProbeBatch) -> bool;
        fn socket_calls(self: &ProbeBatch) -> usize;
        fn policy(address: &[u8]) -> Policy;
        fn common_prefix(destination: &[u8], source: &[u8], interface_prefix: usize) -> usize;
        fn precedes(a: &Rank, b: &Rank) -> bool;
    }
}

use ffi::{Policy, Rank};

struct ProbeBatch {
    remaining: usize,
    socket_calls: usize,
}

fn new_probe_batch(expected: usize) -> Box<ProbeBatch> {
    Box::new(ProbeBatch { remaining: expected, socket_calls: 0 })
}

impl ProbeBatch {
    fn record_socket_call(&mut self) {
        self.socket_calls += 1;
    }
    fn complete_probe(&mut self) -> bool {
        assert!(self.remaining > 0);
        self.remaining -= 1;
        self.remaining == 0
    }
    fn socket_calls(&self) -> usize {
        self.socket_calls
    }
}

fn policy(address: &[u8]) -> Policy {
    let (mapped, scope) = match address {
        [a, b, c, d] => {
            let scope = if *a == 127 || (*a == 169 && *b == 254) { 2 } else { 14 };
            let mapped = u32::from_be_bytes([*a, *b, *c, *d]);
            ((0xffffu128 << 32) | u128::from(mapped), scope)
        }
        address if address.len() == 16 => {
            let mapped = u128::from_be_bytes(address.try_into().unwrap());
            let scope = match address[0..2] {
                [0xff, scope] => u32::from(scope & 0x0f),
                [0xfe, second] if second & 0xc0 == 0x80 => 2,
                [0xfe, second] if second & 0xc0 == 0xc0 => 5,
                _ if mapped == 1 => 2,
                _ => 14,
            };
            (mapped, scope)
        }
        _ => unreachable!("invalid address family"),
    };

    // Longest prefix wins. Conditions are in descending prefix order.
    let (precedence, label) = if mapped == 1 {
        (50, 0)
    } else if mapped >> 32 == 0xffff {
        (35, 4)
    } else if mapped >> 32 == 0 {
        (1, 3)
    } else if mapped >> 96 == 0x2001_0000 {
        (5, 5)
    } else if mapped >> 112 == 0x2002 {
        (30, 2)
    } else if mapped >> 112 == 0x3ffe {
        (1, 12)
    } else if mapped >> 118 == 0x3fb {
        (1, 11)
    } else if mapped >> 121 == 0x7e {
        (3, 13)
    } else {
        (40, 1)
    };
    Policy { scope, precedence, label }
}

fn common_prefix(destination: &[u8], source: &[u8], interface_prefix: usize) -> usize {
    if destination.len() != source.len() {
        return 0;
    }
    let matched = destination
        .iter()
        .zip(source)
        .enumerate()
        .find_map(|(i, (&a, &b))| (a != b).then(|| i * 8 + (a ^ b).leading_zeros() as usize));
    matched.unwrap_or(destination.len() * 8).min(interface_prefix)
}

fn precedes(a: &Rank, b: &Rank) -> bool {
    let key = |rank: &Rank| {
        (
            Reverse(rank.scope_match),
            rank.deprecated,
            Reverse(rank.home),
            Reverse(rank.label_match),
            Reverse(rank.precedence),
            Reverse(rank.native),
            rank.scope,
        )
    };
    let a_key = key(a);
    let b_key = key(b);
    a_key < b_key || (a_key == b_key && a.family_size == b.family_size && a.prefix > b.prefix)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ipv4_scope_is_distinct_from_ipv4_mapped_ipv6_scope() {
        let v4 = policy(&[127, 0, 0, 1]);
        let mapped = 0xffff_7f00_0001u128.to_be_bytes();
        let v6 = policy(&mapped);
        assert_eq!((v4.scope, v4.label, v4.precedence), (2, 4, 35));
        assert_eq!((v6.scope, v6.label, v6.precedence), (14, 4, 35));
        assert_eq!(policy(&0xfec0_0000_0000_0000_0000_0000_0000_0000u128.to_be_bytes()).label, 11);
        assert_eq!(policy(&0xfd00_0000_0000_0000_0000_0000_0000_0000u128.to_be_bytes()).precedence, 3);
    }

    #[test]
    fn prefix_is_clamped_and_last_completion_can_be_cached() {
        assert_eq!(common_prefix(&[127, 0, 0, 1], &[127, 0, 0, 2], 24), 24);
        assert_eq!(common_prefix(&[127, 0, 0, 1], &[127, 0, 0, 2], 32), 30);
        let mut batch = new_probe_batch(2);
        batch.record_socket_call();
        assert!(!batch.complete_probe());
        assert!(batch.complete_probe());
        assert_eq!(batch.socket_calls(), 1);
    }
}
