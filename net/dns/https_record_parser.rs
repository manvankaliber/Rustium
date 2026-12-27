// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::https_record_parser")]
mod ffi {
    enum RecordForm {
        Either,
        Alias,
        Service,
    }

    // Offsets are relative to the original service parameter slice.
    #[derive(Default)]
    struct ByteRange {
        offset: usize,
        length: usize,
    }

    #[derive(Default)]
    struct ParsedRecord {
        valid: bool,
        priority: u16,
        mandatory_keys: Vec<u16>,
        alpn_ids: Vec<ByteRange>,
        no_default_alpn: bool,
        has_port: bool,
        port: u16,
        ipv4_hint: Vec<ByteRange>,
        ech_config: ByteRange,
        ipv6_hint: Vec<ByteRange>,
        trust_anchor_ids: Vec<ByteRange>,
    }

    extern "Rust" {
        fn supported(key: u16) -> bool;
        fn parse_record(priority_bytes: &[u8], params: &[u8], form: RecordForm) -> ParsedRecord;
    }
}

use ffi::{ByteRange, ParsedRecord, RecordForm};

// Wire keys from net/dns/public/dns_protocol.h.
const MANDATORY: u16 = 0;
const ALPN: u16 = 1;
const NO_DEFAULT_ALPN: u16 = 2;
const PORT: u16 = 3;
const IPV4_HINT: u16 = 4;
const ECH_CONFIG: u16 = 5;
const IPV6_HINT: u16 = 6;
const TRUST_ANCHOR_IDS: u16 = 13930;

fn supported(key: u16) -> bool {
    key <= IPV6_HINT || key == TRUST_ANCHOR_IDS
}

fn read_u16(input: &mut &[u8]) -> Option<u16> {
    let (bytes, remaining) = input.split_first_chunk::<2>()?;
    *input = remaining;
    Some(u16::from_be_bytes(*bytes))
}

fn parse_mandatory_keys(mut value: &[u8]) -> Option<Vec<u16>> {
    if value.is_empty() {
        return None;
    }
    let mut keys = Vec::new();
    // The mandatory key cannot list itself, and all other keys are above it.
    let mut last_key = MANDATORY;
    while !value.is_empty() {
        let key = read_u16(&mut value)?;
        if key <= last_key {
            return None;
        }
        keys.push(key);
        last_key = key;
    }
    Some(keys)
}

fn parse_byte_strings(mut value: &[u8], mut offset: usize) -> Option<Vec<ByteRange>> {
    if value.is_empty() {
        return None;
    }
    let mut strings = Vec::new();
    while let Some((&length, bytes)) = value.split_first() {
        let length = usize::from(length);
        if length == 0 {
            return None;
        }
        let (_, remaining) = bytes.split_at_checked(length)?;
        offset += 1;
        strings.push(ByteRange { offset, length });
        offset += length;
        value = remaining;
    }
    Some(strings)
}

fn parse_addresses(value: &[u8], offset: usize, width: usize) -> Option<Vec<ByteRange>> {
    let addresses = value.chunks_exact(width);
    if addresses.len() == 0 || !addresses.remainder().is_empty() {
        return None;
    }
    Some(
        (0..addresses.len())
            .map(|index| ByteRange { offset: offset + index * width, length: width })
            .collect(),
    )
}

fn parse(priority_bytes: &[u8], params: &[u8], form: RecordForm) -> Option<ParsedRecord> {
    let priority = u16::from_be_bytes(priority_bytes.try_into().ok()?);
    match form {
        RecordForm::Either => {}
        RecordForm::Alias if priority == 0 => {}
        RecordForm::Service if priority != 0 => {}
        _ => return None,
    }

    let mut result = ParsedRecord { valid: true, priority, ..ParsedRecord::default() };
    let mut remaining = params;
    let mut last_key = None;
    while !remaining.is_empty() {
        let key = read_u16(&mut remaining)?;
        if last_key.is_some_and(|last| last >= key) {
            return None;
        }
        last_key = Some(key);
        let length = usize::from(read_u16(&mut remaining)?);
        let offset = params.len() - remaining.len();
        let (value, rest) = remaining.split_at_checked(length)?;
        remaining = rest;

        // Alias records require well-formed framing and ordering for every key.
        // The contents of their parameter values are ignored.
        if priority == 0 {
            continue;
        }

        match key {
            MANDATORY => result.mandatory_keys = parse_mandatory_keys(value)?,
            ALPN => result.alpn_ids = parse_byte_strings(value, offset)?,
            NO_DEFAULT_ALPN => {
                if !value.is_empty() {
                    return None;
                }
                result.no_default_alpn = true;
            }
            PORT => {
                result.port = u16::from_be_bytes(value.try_into().ok()?);
                result.has_port = true;
            }
            IPV4_HINT => result.ipv4_hint = parse_addresses(value, offset, 4)?,
            ECH_CONFIG => result.ech_config = ByteRange { offset, length },
            IPV6_HINT => result.ipv6_hint = parse_addresses(value, offset, 16)?,
            TRUST_ANCHOR_IDS => result.trust_anchor_ids = parse_byte_strings(value, offset)?,
            _ => {}
        }
    }
    Some(result)
}

fn parse_record(priority_bytes: &[u8], params: &[u8], form: RecordForm) -> ParsedRecord {
    parse(priority_bytes, params, form).unwrap_or_default()
}

#[cfg(test)]
#[path = "dns_network_https.rs"]
mod tests;
