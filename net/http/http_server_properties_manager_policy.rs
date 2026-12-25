// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::{HashMap, HashSet};

#[cxx::bridge(namespace = "net::http_server_properties_manager_policy")]
mod ffi {
    #[derive(Copy, Clone, PartialEq, Eq)]
    #[repr(u8)]
    enum Protocol {
        Invalid = 0,
        Http2 = 2,
        Quic = 3,
    }

    #[derive(Copy, Clone, PartialEq, Eq)]
    #[repr(u8)]
    enum PrivacyMode {
        Disabled = 0,
        Enabled = 1,
        WithoutClientCerts = 2,
        PartitionedStateAllowed = 3,
        Invalid,
    }

    enum AlternativeStatus {
        Valid,
        InvalidProtocol,
        InvalidHost,
        MissingHost,
        InvalidPort,
    }

    struct AlternativeResult {
        status: AlternativeStatus,
        protocol: Protocol,
        port: u16,
    }

    struct AlternativeServiceCandidate {
        expiration: i64,
        protocol: u8,
    }

    enum ExpiryStatus {
        Invalid,
        RelativeSeconds,
        AbsoluteMicroseconds,
    }

    struct Expiration {
        status: ExpiryStatus,
        value: i64,
    }

    enum BrokenStatus {
        CountOnly,
        HasUntil,
        InvalidCount,
        NegativeCount,
        InvalidUntil,
        MissingFields,
    }

    struct BrokenFields {
        status: BrokenStatus,
        keep_count: bool,
        until_unix_seconds: i64,
    }

    extern "Rust" {
        type CanonicalSuffixes;

        fn pref_version() -> i32;
        fn broken_service_limit() -> usize;
        fn decode_alternative_service(
            protocol: &[u8],
            host_optional: bool,
            host_present: bool,
            host_is_string: bool,
            port: i32,
        ) -> AlternativeResult;
        fn decode_privacy_path(path: &[u8]) -> PrivacyMode;
        fn encode_privacy_path(mode: PrivacyMode) -> &'static str;
        fn decode_expiration(present: bool, value: &[u8]) -> Expiration;
        fn encode_expiration(value: i64) -> String;
        fn load_alternative_service(now: i64, expiration: i64) -> bool;
        fn persisted_alternative_services(
            candidates: &[AlternativeServiceCandidate],
            now: i64,
        ) -> Vec<usize>;
        fn decode_broken_fields(
            count_present: bool,
            count: i32,
            count_is_integer: bool,
            until_present: bool,
            until: &[u8],
        ) -> BrokenFields;
        fn new_canonical_suffixes() -> Box<CanonicalSuffixes>;
        fn claim(self: &mut CanonicalSuffixes, partition: usize, suffix: &[u8]) -> bool;
    }
}

use ffi::{
    AlternativeResult, AlternativeServiceCandidate, AlternativeStatus, BrokenFields, BrokenStatus,
    Expiration, ExpiryStatus, PrivacyMode, Protocol,
};

const DAY_IN_SECONDS: i64 = 24 * 60 * 60;

fn pref_version() -> i32 {
    5
}

fn broken_service_limit() -> usize {
    200
}

fn decode_protocol(protocol: &[u8]) -> Protocol {
    match protocol {
        b"h2" => Protocol::Http2,
        b"quic" | b"hq" => Protocol::Quic,
        _ => Protocol::Invalid,
    }
}

fn valid_protocol(protocol: Protocol) -> bool {
    matches!(protocol, Protocol::Http2 | Protocol::Quic)
}

fn decode_alternative_service(
    protocol: &[u8],
    host_optional: bool,
    host_present: bool,
    host_is_string: bool,
    port: i32,
) -> AlternativeResult {
    let protocol = decode_protocol(protocol);
    let status = if !valid_protocol(protocol) {
        AlternativeStatus::InvalidProtocol
    } else if host_present && !host_is_string {
        AlternativeStatus::InvalidHost
    } else if !host_present && !host_optional {
        AlternativeStatus::MissingHost
    } else if let Ok(port) = u16::try_from(port) {
        return AlternativeResult { status: AlternativeStatus::Valid, protocol, port };
    } else {
        AlternativeStatus::InvalidPort
    };
    AlternativeResult { status, protocol, port: 0 }
}

#[derive(Default)]
struct CanonicalSuffixes {
    partitions: HashMap<usize, HashSet<Vec<u8>>>,
}

fn new_canonical_suffixes() -> Box<CanonicalSuffixes> {
    Box::new(CanonicalSuffixes::default())
}

impl CanonicalSuffixes {
    fn claim(&mut self, partition: usize, suffix: &[u8]) -> bool {
        let suffixes = self.partitions.entry(partition).or_default();
        if suffixes.contains(suffix) {
            return false;
        }
        suffixes.insert(suffix.to_vec())
    }
}

const PRIVACY_PATHS: &[(PrivacyMode, &str)] = &[
    (PrivacyMode::Enabled, "/private"),
    (PrivacyMode::WithoutClientCerts, "/private_without_client_certs"),
    (PrivacyMode::PartitionedStateAllowed, "/private_partitioned_state_allowed"),
];

fn decode_privacy_path(path: &[u8]) -> PrivacyMode {
    if path == b"/" {
        return PrivacyMode::Disabled;
    }
    PRIVACY_PATHS
        .iter()
        .find_map(|&(mode, candidate)| (candidate.as_bytes() == path).then_some(mode))
        .unwrap_or(PrivacyMode::Invalid)
}

fn encode_privacy_path(mode: PrivacyMode) -> &'static str {
    PRIVACY_PATHS
        .iter()
        .find_map(|&(candidate, path)| (candidate == mode).then_some(path))
        .unwrap_or("")
}

fn parse_signed_decimal(value: &[u8]) -> Option<i64> {
    // Like base::StringToInt64, accept an optional sign and reject whitespace,
    // trailing bytes, and overflow.
    std::str::from_utf8(value).ok()?.parse().ok()
}

fn decode_expiration(present: bool, value: &[u8]) -> Expiration {
    if !present {
        return Expiration { status: ExpiryStatus::RelativeSeconds, value: DAY_IN_SECONDS };
    }
    match parse_signed_decimal(value) {
        Some(value) => Expiration { status: ExpiryStatus::AbsoluteMicroseconds, value },
        None => Expiration { status: ExpiryStatus::Invalid, value: 0 },
    }
}

fn encode_expiration(value: i64) -> String {
    value.to_string()
}

fn load_alternative_service(now: i64, expiration: i64) -> bool {
    now < expiration
}

fn persisted_alternative_services(
    candidates: &[AlternativeServiceCandidate],
    now: i64,
) -> Vec<usize> {
    candidates
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| {
            let protocol = Protocol { repr: candidate.protocol };
            (candidate.expiration >= now && valid_protocol(protocol)).then_some(index)
        })
        .collect()
}

fn decode_broken_fields(
    count_present: bool,
    count: i32,
    count_is_integer: bool,
    until_present: bool,
    until: &[u8],
) -> BrokenFields {
    let mut fields = BrokenFields {
        status: BrokenStatus::MissingFields,
        keep_count: false,
        until_unix_seconds: 0,
    };
    if count_present {
        if !count_is_integer {
            fields.status = BrokenStatus::InvalidCount;
            return fields;
        }
        if count < 0 {
            fields.status = BrokenStatus::NegativeCount;
            return fields;
        }
        // Keep the recently broken entry even if its expiry is malformed.
        fields.keep_count = true;
        fields.status = BrokenStatus::CountOnly;
    }
    if until_present {
        match parse_signed_decimal(until) {
            Some(value) => {
                fields.status = BrokenStatus::HasUntil;
                fields.until_unix_seconds = value;
            }
            None => fields.status = BrokenStatus::InvalidUntil,
        }
    }
    fields
}
