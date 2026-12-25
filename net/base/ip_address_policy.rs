// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::ip_address_policy")]
mod ffi {
    // Discriminants match net::Dns64PrefixLength.
    #[repr(i32)]
    enum Dns64Prefix {
        Bits32 = 0,
        Bits40 = 1,
        Bits48 = 2,
        Bits56 = 3,
        Bits64 = 4,
        Bits96 = 5,
        Invalid = 6,
    }

    extern "Rust" {
        fn bytes_less(address: &[u8], other: &[u8]) -> bool;
        fn bytes_equal(address: &[u8], other: &[u8]) -> bool;
        fn is_publicly_routable(address: &[u8]) -> bool;
        fn is_multicast(address: &[u8]) -> bool;
        fn is_zero(address: &[u8]) -> bool;
        fn is_ipv4_mapped_ipv6(address: &[u8]) -> bool;
        fn is_loopback(address: &[u8]) -> bool;
        fn is_link_local(address: &[u8]) -> bool;
        fn is_unique_local_ipv6(address: &[u8]) -> bool;
        fn create_mask(prefix_length: usize, out: &mut [u8]) -> bool;
        fn matches_prefix(address: &[u8], prefix: &[u8], prefix_length: usize) -> bool;
        fn common_prefix_length(address: &[u8], other: &[u8]) -> usize;
        fn mask_prefix_length(mask: &[u8]) -> usize;
        fn map_ipv4(address: &[u8], out: &mut [u8]);
        fn unmap_ipv4(address: &[u8], out: &mut [u8]) -> bool;
        fn extract_pref64(address: &[u8]) -> Dns64Prefix;
        fn embed_ipv4(ipv4: &[u8], ipv6: &[u8], prefix: Dns64Prefix, out: &mut [u8]) -> usize;
    }
}

use ffi::Dns64Prefix;

const IPV4_SIZE: usize = 4;
const IPV6_SIZE: usize = 16;
// RFC 4291, section 2.5.5.2.
const IPV4_MAPPED_PREFIX: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff];

fn bytes_less(address: &[u8], other: &[u8]) -> bool {
    address.len().cmp(&other.len()).then_with(|| address.cmp(other)).is_lt()
}

fn bytes_equal(address: &[u8], other: &[u8]) -> bool {
    address == other
}

fn has_prefix(address: &[u8], prefix: &[u8], length: usize) -> bool {
    let whole_bytes = length / 8;
    let remaining_bits = length % 8;
    address[..whole_bytes] == prefix[..whole_bytes]
        && (remaining_bits == 0
            || (address[whole_bytes] ^ prefix[whole_bytes]).leading_zeros() as usize
                >= remaining_bits)
}

fn mapped_ipv4(address: &[u8]) -> Option<&[u8]> {
    if address.len() == IPV6_SIZE {
        address.strip_prefix(IPV4_MAPPED_PREFIX.as_slice())
    } else {
        None
    }
}

fn ipv4_address_or_payload(address: &[u8]) -> Option<&[u8]> {
    if address.len() == IPV4_SIZE {
        Some(address)
    } else {
        mapped_ipv4(address)
    }
}

fn is_publicly_routable_ipv4(address: &[u8]) -> bool {
    // Consolidated reserved ranges from the IANA IPv4 address space and
    // special-purpose registries.
    const RESERVED_RANGES: [([u8; IPV4_SIZE], usize); 14] = [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([100, 64, 0, 0], 10),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 24),
        ([192, 0, 2, 0], 24),
        ([192, 88, 99, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([224, 0, 0, 0], 3),
    ];
    !RESERVED_RANGES.iter().any(|(prefix, length)| has_prefix(address, prefix, *length))
}

fn is_publicly_routable(address: &[u8]) -> bool {
    match address.len() {
        IPV4_SIZE => is_publicly_routable_ipv4(address),
        IPV6_SIZE => {
            // IANA global unicast (2000::/3) and multicast (ff00::/8).
            has_prefix(address, &[0x20], 3)
                || address[0] == 0xff
                || mapped_ipv4(address).is_some_and(is_publicly_routable_ipv4)
        }
        // Empty addresses and other byte lengths are treated as routable.
        _ => true,
    }
}

fn is_multicast(address: &[u8]) -> bool {
    if let Some(ipv4) = ipv4_address_or_payload(address) {
        return has_prefix(ipv4, &[224], 4);
    }
    address.len() == IPV6_SIZE && address[0] == 0xff
}

fn is_zero(address: &[u8]) -> bool {
    !address.is_empty() && address.iter().all(|&byte| byte == 0)
}

fn is_ipv4_mapped_ipv6(address: &[u8]) -> bool {
    mapped_ipv4(address).is_some()
}

fn is_loopback(address: &[u8]) -> bool {
    match address.len() {
        IPV4_SIZE => address[0] == 127,
        IPV6_SIZE => address == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        _ => false,
    }
}

fn is_link_local(address: &[u8]) -> bool {
    if let Some(ipv4) = ipv4_address_or_payload(address) {
        return ipv4.starts_with(&[169, 254]);
    }
    address.len() == IPV6_SIZE && has_prefix(address, &[0xfe, 0x80], 10)
}

fn is_unique_local_ipv6(address: &[u8]) -> bool {
    address.len() == IPV6_SIZE && has_prefix(address, &[0xfc], 7)
}

fn create_mask(prefix_length: usize, out: &mut [u8]) -> bool {
    if prefix_length > out.len() * 8 {
        return false;
    }
    let (whole, rest) = out.split_at_mut(prefix_length / 8);
    whole.fill(u8::MAX);
    rest.fill(0);
    let remaining_bits = prefix_length % 8;
    if remaining_bits != 0 {
        rest[0] = u8::MAX << (8 - remaining_bits);
    }
    true
}

fn map_ipv4(address: &[u8], out: &mut [u8]) {
    let (prefix, payload) = out.split_at_mut(IPV4_MAPPED_PREFIX.len());
    prefix.copy_from_slice(&IPV4_MAPPED_PREFIX);
    payload.copy_from_slice(address);
}

fn unmap_ipv4(address: &[u8], out: &mut [u8]) -> bool {
    let Some(ipv4) = mapped_ipv4(address) else {
        return false;
    };
    out.copy_from_slice(ipv4);
    true
}

fn matches_prefix(address: &[u8], prefix: &[u8], prefix_length: usize) -> bool {
    if address.len() == prefix.len() {
        return has_prefix(address, prefix, prefix_length);
    }

    let mut mapped = [0; IPV6_SIZE];
    if address.len() == IPV4_SIZE {
        map_ipv4(address, &mut mapped);
        has_prefix(&mapped, prefix, prefix_length)
    } else {
        map_ipv4(prefix, &mut mapped);
        // An IPv4 prefix only matches the mapped IPv6 range.
        has_prefix(address, &mapped, IPV4_MAPPED_PREFIX.len() * 8 + prefix_length)
    }
}

fn common_prefix_length(address: &[u8], other: &[u8]) -> usize {
    let mut matched = 0;
    for (&left, &right) in address.iter().zip(other) {
        let diff = left ^ right;
        if diff != 0 {
            return matched + diff.leading_zeros() as usize;
        }
        matched += 8;
    }
    matched
}

fn mask_prefix_length(mask: &[u8]) -> usize {
    common_prefix_length(mask, &[u8::MAX; IPV6_SIZE])
}

fn dns64_prefix_bytes(prefix: Dns64Prefix) -> usize {
    match prefix {
        Dns64Prefix::Bits32 => 4,
        Dns64Prefix::Bits40 => 5,
        Dns64Prefix::Bits48 => 6,
        Dns64Prefix::Bits56 => 7,
        Dns64Prefix::Bits64 => 8,
        Dns64Prefix::Bits96 => 12,
        Dns64Prefix::Invalid => 0,
        _ => unreachable!("unknown DNS64 prefix length"),
    }
}

fn extract_pref64(address: &[u8]) -> Dns64Prefix {
    // Keep longest-first precedence for inputs that match multiple layouts.
    for prefix in [
        Dns64Prefix::Bits96,
        Dns64Prefix::Bits64,
        Dns64Prefix::Bits56,
        Dns64Prefix::Bits48,
        Dns64Prefix::Bits40,
        Dns64Prefix::Bits32,
    ] {
        let bytes = dns64_prefix_bytes(prefix);
        let (first, second) = match bytes {
            12 => (&address[12..], &[][..]),
            4 => (&address[4..8], &[][..]),
            // RFC 6052 inserts the reserved octet at byte 8.
            _ => (&address[bytes..8], &address[9..9 + bytes - 4]),
        };
        let ipv4 = first.iter().chain(second).copied();
        if ipv4.clone().eq([192, 0, 0, 170]) || ipv4.eq([192, 0, 0, 171]) {
            return prefix;
        }
    }
    Dns64Prefix::Invalid
}

fn embed_ipv4(ipv4: &[u8], ipv6: &[u8], prefix: Dns64Prefix, out: &mut [u8]) -> usize {
    let prefix_bytes = dns64_prefix_bytes(prefix);
    if prefix_bytes == 0 {
        return 0;
    }

    let length = 12 + ipv4.len();
    let (prefix_out, payload) = out[..length].split_at_mut(prefix_bytes);
    prefix_out.copy_from_slice(&ipv6[..prefix_bytes]);
    payload.fill(0);
    if prefix_bytes == 4 || prefix_bytes == 12 {
        payload[..ipv4.len()].copy_from_slice(ipv4);
    } else {
        let before_reserved = 8 - prefix_bytes;
        let (first, second) = ipv4.split_at(before_reserved);
        payload[..before_reserved].copy_from_slice(first);
        payload[before_reserved + 1..][..second.len()].copy_from_slice(second);
    }
    length
}
