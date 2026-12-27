// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::BTreeSet;

#[cxx::bridge(namespace = "net::dns_nat64")]
mod ffi {
    struct Address {
        bytes: [u8; 16],
        length: usize,
    }

    extern "Rust" {
        type Synthesis;
        fn new_synthesis(original: &[u8]) -> Box<Synthesis>;
        fn add_answer(self: &mut Synthesis, bytes: &[u8]);
        fn finish(self: &mut Synthesis) -> Vec<Address>;
    }
}

use ffi::Address;

const FORMATS: [(usize, [usize; 4]); 6] = [
    (12, [12, 13, 14, 15]),
    (8, [9, 10, 11, 12]),
    (7, [7, 9, 10, 11]),
    (6, [6, 7, 9, 10]),
    (5, [5, 6, 7, 9]),
    (4, [4, 5, 6, 7]),
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    bytes: [u8; 16],
    length: usize,
}

struct Synthesis {
    original: Key,
    seen: BTreeSet<Key>,
    addresses: Vec<Address>,
}

fn new_synthesis(original: &[u8]) -> Box<Synthesis> {
    let mut bytes = [0; 16];
    bytes[..original.len()].copy_from_slice(original);
    Box::new(Synthesis {
        original: Key { bytes, length: original.len() },
        seen: BTreeSet::new(),
        addresses: Vec::new(),
    })
}

impl Synthesis {
    fn add_answer(&mut self, probe: &[u8]) {
        let mut address = self.original;
        if probe.len() == 16 && self.original.length == 4 {
            for (prefix, positions) in FORMATS {
                let [a, b, c, d] = positions.map(|i| probe[i]);
                if a == 192 && b == 0 && c == 0 && matches!(d, 170 | 171) {
                    let mut bytes = [0; 16];
                    bytes[..prefix].copy_from_slice(&probe[..prefix]);
                    for (i, position) in positions.into_iter().enumerate() {
                        bytes[position] = self.original.bytes[i];
                    }
                    address = Key { bytes, length: 16 };
                    break;
                }
            }
        }
        self.add(address);
    }

    fn add(&mut self, address: Key) {
        if self.seen.insert(address) {
            self.addresses.push(Address { bytes: address.bytes, length: address.length });
        }
    }

    fn finish(&mut self) -> Vec<Address> {
        if self.addresses.is_empty() {
            let original = self.original;
            self.add(original);
        }
        std::mem::take(&mut self.addresses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supported_prefixes_keep_the_reserved_octet_and_suffix_zero() {
        for (prefix, positions) in FORMATS {
            let mut probe = [0x5a; 16];
            for (i, position) in positions.iter().enumerate() {
                probe[*position] = [192, 0, 0, 171][i];
            }
            let mut synthesis = new_synthesis(&[1, 2, 3, 4]);
            synthesis.add_answer(&probe);
            synthesis.add_answer(&probe);
            let result = synthesis.finish();
            assert_eq!(result.len(), 1);
            assert_eq!(result[0].length, 16);
            let mut expected = [0; 16];
            expected[..prefix].copy_from_slice(&probe[..prefix]);
            for (i, position) in positions.iter().enumerate() {
                expected[*position] = (i + 1) as u8;
            }
            assert_eq!(result[0].bytes, expected);
        }
    }

    #[test]
    fn unrecognized_probe_preserves_ipv4_in_resolver_order() {
        let mut synthesis = new_synthesis(&[10, 20, 30, 40]);
        synthesis.add_answer(&[0; 16]);
        let mut probe = [42; 16];
        probe[12..].copy_from_slice(&[192, 0, 0, 170]);
        synthesis.add_answer(&probe);
        let result = synthesis.finish();
        assert_eq!(result.iter().map(|record| record.length).collect::<Vec<_>>(), [4, 16]);
    }
}
