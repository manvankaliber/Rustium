// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::http_server_properties_impl")]
mod ffi {
    enum NormalizedScheme {
        Unchanged,
        Http,
        Https,
    }

    enum AlternativeAction {
        Remove,
        Skip,
        ReturnHttp2,
        ReturnQuic,
    }

    struct StoredAlternative {
        expiration_us: i64,
        protocol: u8,
        same_endpoint: bool,
        action: AlternativeAction,
    }

    struct AlternativeChange {
        old_expiration_us: i64,
        new_expiration_us: i64,
        same_service: bool,
        same_versions: bool,
    }

    struct ServerInfoFields {
        supports_spdy: bool,
        alternative_services: bool,
        network_stats: bool,
    }

    struct HintFields {
        host_start: usize,
        host_end: usize,
        port_end: usize,
        alternate_port_end: usize,
    }

    enum PortStatus {
        Valid,
        Malformed,
        OutOfRange,
    }

    struct HintPort {
        status: PortStatus,
        value: i32,
    }

    enum PreferenceWrite {
        Skip,
        DeferUntilLoad,
        Schedule,
    }

    extern "Rust" {
        fn normalize_scheme(scheme: &[u8]) -> NormalizedScheme;
        fn canonical_suffixes() -> Vec<String>;
        fn canonical_suffix_index(host: &[u8]) -> usize;
        fn wildcard_suffix_offsets(host: &[u8]) -> Vec<usize>;
        fn quic_hint_fields(hints: &[u8]) -> Vec<HintFields>;
        fn parse_hint_port(input: &[u8]) -> HintPort;
        fn classify_stored_alternatives(
            candidates: &mut [StoredAlternative],
            now_us: i64,
            canonical: bool,
        ) -> bool;
        fn default_quic_eligible(enabled: bool, scheme: &[u8], port: u16, has_host: bool) -> bool;
        fn should_persist_alternatives(changes: &[AlternativeChange], now_us: i64) -> bool;
        fn server_info_fields_to_merge(
            persisted: ServerInfoFields,
            live: ServerInfoFields,
        ) -> ServerInfoFields;
        fn preference_write_action(
            timer_running: bool,
            has_manager: bool,
            initialized: bool,
        ) -> PreferenceWrite;
    }
}

const CANONICAL_SUFFIXES: &[&str] =
    &[".ggpht.com", ".c.youtube.com", ".googlevideo.com", ".googleusercontent.com", ".gvt1.com"];

// Keep in sync with the assertions next to the native NextProto adapter.
const HTTP2: u8 = 2;
const QUIC: u8 = 3;

fn normalize_scheme(scheme: &[u8]) -> ffi::NormalizedScheme {
    match scheme {
        b"ws" => ffi::NormalizedScheme::Http,
        b"wss" => ffi::NormalizedScheme::Https,
        _ => ffi::NormalizedScheme::Unchanged,
    }
}

fn canonical_suffixes() -> Vec<String> {
    CANONICAL_SUFFIXES.iter().map(|suffix| (*suffix).to_owned()).collect()
}

fn canonical_suffix_index(host: &[u8]) -> usize {
    CANONICAL_SUFFIXES
        .iter()
        .position(|suffix| {
            host.len()
                .checked_sub(suffix.len())
                .is_some_and(|start| host[start..].eq_ignore_ascii_case(suffix.as_bytes()))
        })
        .unwrap_or(CANONICAL_SUFFIXES.len())
}

fn wildcard_suffix_offsets(host: &[u8]) -> Vec<usize> {
    host.iter().enumerate().filter_map(|(offset, &byte)| (byte == b'.').then_some(offset)).collect()
}

fn quic_hint_fields(hints: &[u8]) -> Vec<ffi::HintFields> {
    let mut field_ends = hints
        .iter()
        .enumerate()
        .filter_map(|(offset, &byte)| (byte == b',').then_some(offset))
        .chain(std::iter::once(hints.len()));
    let mut result = Vec::new();
    let mut host_start = 0;
    while let Some(host_end) = field_ends.next() {
        let (Some(port_end), Some(alternate_port_end)) = (field_ends.next(), field_ends.next())
        else {
            // An incomplete tuple invalidates the entire parameter.
            return Vec::new();
        };
        result.push(ffi::HintFields { host_start, host_end, port_end, alternate_port_end });
        if alternate_port_end == hints.len() {
            break;
        }
        host_start = alternate_port_end + 1;
    }
    result
}

fn parse_hint_port(input: &[u8]) -> ffi::HintPort {
    let Some(value) = std::str::from_utf8(input).ok().and_then(|text| text.parse::<i32>().ok())
    else {
        return ffi::HintPort { status: ffi::PortStatus::Malformed, value: 0 };
    };
    let status = if (1..=i32::from(u16::MAX)).contains(&value) {
        ffi::PortStatus::Valid
    } else {
        ffi::PortStatus::OutOfRange
    };
    ffi::HintPort { status, value }
}

fn classify_stored_alternatives(
    candidates: &mut [ffi::StoredAlternative],
    now_us: i64,
    canonical: bool,
) -> bool {
    let mut has_unexpired = false;
    for candidate in candidates {
        if candidate.expiration_us < now_us {
            candidate.action = ffi::AlternativeAction::Remove;
            continue;
        }

        // Even a filtered alternative keeps the stored entry authoritative.
        has_unexpired = true;
        candidate.action = match candidate.protocol {
            HTTP2 if !canonical && candidate.same_endpoint => ffi::AlternativeAction::Skip,
            QUIC => ffi::AlternativeAction::ReturnQuic,
            _ => ffi::AlternativeAction::ReturnHttp2,
        };
    }
    has_unexpired
}

fn default_quic_eligible(enabled: bool, scheme: &[u8], port: u16, has_host: bool) -> bool {
    enabled && scheme == b"https" && port != 0 && has_host
}

fn should_persist_alternatives(changes: &[ffi::AlternativeChange], now_us: i64) -> bool {
    changes.iter().any(|change| {
        let old_lifetime = change.old_expiration_us.saturating_sub(now_us);
        let new_lifetime = change.new_expiration_us.saturating_sub(now_us);
        !change.same_service
            || new_lifetime > old_lifetime.saturating_mul(2)
            || new_lifetime.saturating_mul(2) < old_lifetime
            || !change.same_versions
    })
}

fn server_info_fields_to_merge(
    persisted: ffi::ServerInfoFields,
    live: ffi::ServerInfoFields,
) -> ffi::ServerInfoFields {
    // A present persisted value, including false or an empty list, wins.
    ffi::ServerInfoFields {
        supports_spdy: !persisted.supports_spdy && live.supports_spdy,
        alternative_services: !persisted.alternative_services && live.alternative_services,
        network_stats: !persisted.network_stats && live.network_stats,
    }
}

fn preference_write_action(
    timer_running: bool,
    has_manager: bool,
    initialized: bool,
) -> ffi::PreferenceWrite {
    if timer_running || !has_manager {
        ffi::PreferenceWrite::Skip
    } else if initialized {
        ffi::PreferenceWrite::Schedule
    } else {
        ffi::PreferenceWrite::DeferUntilLoad
    }
}
