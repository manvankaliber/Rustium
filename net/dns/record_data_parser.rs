// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::record_data_parser")]
mod ffi {
    enum SizedRecord {
        A,
        Aaaa,
        Srv,
        Https,
    }

    struct SrvFields {
        priority: u16,
        weight: u16,
        port: u16,
        // Zero indicates a truncated fixed header.
        target_offset: usize,
    }

    struct TxtRange {
        start: usize,
        length: usize,
    }

    extern "Rust" {
        fn has_valid_size(size: usize, record: SizedRecord) -> bool;
        fn parse_srv(data: &[u8]) -> SrvFields;
        fn parse_txt(data: &[u8]) -> Vec<TxtRange>;
        fn nsec_bitmap_offset(data: &[u8], next_domain_length: usize) -> usize;
    }
}

const SRV_HEADER_SIZE: usize = 6;
const NSEC_BITMAP_HEADER_SIZE: usize = 2;

fn has_valid_size(size: usize, record: ffi::SizedRecord) -> bool {
    match record {
        ffi::SizedRecord::A => size == 4,
        ffi::SizedRecord::Aaaa => size == 16,
        ffi::SizedRecord::Srv => size >= SRV_HEADER_SIZE,
        // Priority followed by at least the root label.
        ffi::SizedRecord::Https => size >= 3,
        _ => false,
    }
}

fn parse_srv(data: &[u8]) -> ffi::SrvFields {
    let Some(&[p0, p1, w0, w1, port0, port1]) = data.first_chunk::<SRV_HEADER_SIZE>() else {
        return ffi::SrvFields { priority: 0, weight: 0, port: 0, target_offset: 0 };
    };
    ffi::SrvFields {
        priority: u16::from_be_bytes([p0, p1]),
        weight: u16::from_be_bytes([w0, w1]),
        port: u16::from_be_bytes([port0, port1]),
        target_offset: SRV_HEADER_SIZE,
    }
}

// A valid TXT record has at least one entry. Report an empty vector for an
// empty or truncated record. The caller copies the indicated bytes into strings.
fn parse_txt(data: &[u8]) -> Vec<ffi::TxtRange> {
    let mut entries = Vec::new();
    let mut remaining = data;
    while let Some((&length, payload)) = remaining.split_first() {
        let length = usize::from(length);
        let Some((_, rest)) = payload.split_at_checked(length) else {
            return Vec::new();
        };
        entries.push(ffi::TxtRange { start: data.len() - payload.len(), length });
        remaining = rest;
    }
    entries
}

// mDNS uses exactly one bitmap block with block number zero and 1 to 32 bytes.
// A zero offset indicates a malformed record or a failed native name read.
fn nsec_bitmap_offset(data: &[u8], next_domain_length: usize) -> usize {
    if next_domain_length == 0 {
        return 0;
    }
    match data.get(next_domain_length..) {
        Some([0, length, bitmap @ ..])
            if (1..=32).contains(length) && bitmap.len() == usize::from(*length) =>
        {
            next_domain_length + NSEC_BITMAP_HEADER_SIZE
        }
        _ => 0,
    }
}
