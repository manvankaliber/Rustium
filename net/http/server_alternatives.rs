// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Alternative service selection for HTTP stream jobs. Native code supplies
//! canonicalized URL components and performs partitioned LRU lookups. Hints
//! are static configuration and survive a clear of learned properties.

use std::collections::BTreeMap;

#[cxx::bridge(namespace = "net::server_alternatives")]
mod ffi {
    struct HintFields {
        host: usize,
        port: usize,
        alternate: usize,
        end: usize,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum HintError {
        None,
        InvalidHost,
        InvalidSuffix,
        ParsePort,
        PortRange,
        ParseAlternate,
        AlternateRange,
    }

    struct Hint {
        error: HintError,
        port: i32,
        alternate: i32,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Source {
        Origin,
        Canonical,
        Quic,
        Done,
    }

    struct Choice {
        source: Source,
        port: u16,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Disposition {
        Expire,
        Suppress,
        Use,
        CheckBroken,
    }

    extern "Rust" {
        type Hints;
        fn new_hints() -> Box<Hints>;
        fn hint_fields(input: &[u8]) -> Vec<HintFields>;
        fn validate_hint(
            host: &[u8],
            valid_host: bool,
            suffix: bool,
            port: &[u8],
            alternate: &[u8],
        ) -> Hint;
        fn set(self: &mut Hints, host: &[u8], port: u16, alternate: u16, suffix: bool);
        fn set_default(self: &mut Hints, enabled: bool);
        fn default_enabled(self: &Hints) -> bool;
        fn after_cache(
            self: &Hints,
            source: Source,
            live: bool,
            https: bool,
            host: &[u8],
            port: u16,
        ) -> Choice;
        fn consider(
            source: Source,
            expired: bool,
            http2: bool,
            same_port: bool,
            host: &[u8],
            origin: &[u8],
        ) -> Disposition;
        fn persist_change(
            old_remaining: i64,
            new_remaining: i64,
            same_endpoint: bool,
            same_versions: bool,
        ) -> bool;
        fn broken_delay(count: i32, initial: i64, maximum: i64, backoff_from_initial: bool) -> i64;
    }
}

use ffi::{Choice, Disposition, HintError, Source};

fn hint_fields(input: &[u8]) -> Vec<ffi::HintFields> {
    // All triples in a feature parameter must be complete. Empty fields
    // inside a complete triple are retained for independent validation.
    let mut fields = Vec::new();
    let mut start = 0;
    let mut commas = input.iter().enumerate().filter_map(|(i, b)| (*b == b',').then_some(i));
    loop {
        let (Some(first), Some(second)) = (commas.next(), commas.next()) else {
            return Vec::new();
        };
        let end = commas.next().unwrap_or(input.len());
        fields.push(ffi::HintFields { host: start, port: first + 1, alternate: second + 1, end });
        if end == input.len() {
            return fields;
        }
        start = end + 1;
    }
}

fn validate_hint(
    host: &[u8],
    valid_host: bool,
    suffix: bool,
    port: &[u8],
    alternate: &[u8],
) -> ffi::Hint {
    fn number(input: &[u8]) -> Option<i32> {
        // StringToInt accepts a single leading sign, but rejects whitespace,
        // truncation, overflow, and embedded NULs.
        std::str::from_utf8(input).ok()?.parse().ok()
    }
    let mut hint = ffi::Hint { error: HintError::None, port: 0, alternate: 0 };
    if suffix && !host.starts_with(b".") {
        hint.error = HintError::InvalidSuffix;
    } else if !suffix && !valid_host {
        hint.error = HintError::InvalidHost;
    } else if let Some(port) = number(port) {
        hint.port = port;
        if !(1..=65535).contains(&port) {
            hint.error = HintError::PortRange;
        } else if let Some(alt) = number(alternate) {
            hint.alternate = alt;
            if !(1..=65535).contains(&alt) {
                hint.error = HintError::AlternateRange;
            }
        } else {
            hint.error = HintError::ParseAlternate;
        }
    } else {
        hint.error = HintError::ParsePort;
    }
    hint
}

type Ports = BTreeMap<u16, BTreeMap<Vec<u8>, u16>>;

#[derive(Default)]
pub struct Hints {
    exact: Ports,
    suffix: Ports,
    try_by_default: bool,
}

fn new_hints() -> Box<Hints> {
    Box::default()
}

impl Hints {
    fn set(&mut self, host: &[u8], port: u16, alternate: u16, suffix: bool) {
        let entries = if suffix { &mut self.suffix } else { &mut self.exact };
        entries.entry(port).or_default().insert(host.to_vec(), alternate);
    }

    fn set_default(&mut self, enabled: bool) {
        self.try_by_default = enabled;
    }

    fn default_enabled(&self) -> bool {
        self.try_by_default
    }

    fn lookup(&self, host: &[u8], port: u16) -> Option<u16> {
        if let Some(&alternate) = self.exact.get(&port).and_then(|entries| entries.get(host)) {
            return Some(alternate);
        }
        let suffixes = self.suffix.get(&port)?;
        // Include the dot in the key. Start at the most specific suffix,
        // and never match an apex to its own wildcard.
        host.iter()
            .enumerate()
            .filter(|(_, b)| **b == b'.')
            .find_map(|(i, _)| suffixes.get(&host[i..]).copied())
    }

    fn after_cache(
        &self,
        source: Source,
        live: bool,
        https: bool,
        host: &[u8],
        port: u16,
    ) -> Choice {
        let done = Choice { source: Source::Done, port: 0 };
        // Any unexpired cache entry blocks fallback, even if filtered as
        // redundant HTTP/2 or broken on the canonical origin. Likewise a
        // configured hint is terminal even when its QUIC check later fails.
        if live || !https {
            return done;
        }
        if source == Source::Origin {
            return match self.lookup(host, port) {
                Some(port) => Choice { source: Source::Quic, port },
                None => Choice { source: Source::Canonical, port: 0 },
            };
        }
        if source == Source::Canonical && self.try_by_default && port != 0 && !host.is_empty() {
            return Choice { source: Source::Quic, port };
        }
        done
    }
}

fn consider(
    source: Source,
    expired: bool,
    http2: bool,
    same_port: bool,
    host: &[u8],
    origin: &[u8],
) -> Disposition {
    if expired {
        Disposition::Expire
    } else if source == Source::Canonical {
        Disposition::CheckBroken
    } else if http2 && same_port && (host.is_empty() || host == origin) {
        Disposition::Suppress
    } else {
        Disposition::Use
    }
}

fn persist_change(
    old_remaining: i64,
    new_remaining: i64,
    same_endpoint: bool,
    same_versions: bool,
) -> bool {
    !same_endpoint
        || !same_versions
        || new_remaining > old_remaining.saturating_mul(2)
        || new_remaining.saturating_mul(2) < old_remaining
}

fn broken_delay(count: i32, initial: i64, maximum: i64, backoff_from_initial: bool) -> i64 {
    const DEFAULT: i64 = 300_000_000;
    let initial = initial.clamp(1_000_000, DEFAULT);
    // The first failure intentionally bypasses the maximum. Later failures
    // use either the clamped initial interval or the legacy five-minute base.
    if count <= 0 {
        return initial;
    }
    let shift = count.min(18);
    let delay = if backoff_from_initial { initial << shift } else { DEFAULT << (shift - 1) };
    delay.min(maximum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_triplets_and_empty_fields() {
        for s in [b"".as_slice(), b"a", b"a,443", b"a,1,2,", b"a,1,2,b,3", b"a,1,2,b,3,4,c"] {
            assert!(hint_fields(s).is_empty());
        }
        let raw = b"a,,2,, 3,4";
        let fields = hint_fields(raw);
        assert_eq!(fields.len(), 2);
        let parts: Vec<_> = fields
            .iter()
            .map(|h| {
                (&raw[h.host..h.port - 1], &raw[h.port..h.alternate - 1], &raw[h.alternate..h.end])
            })
            .collect();
        assert_eq!(parts[0], (b"a".as_slice(), b"".as_slice(), b"2".as_slice()));
        assert_eq!(parts[1], (b"".as_slice(), b" 3".as_slice(), b"4".as_slice()));
    }

    #[test]
    fn validates_exact_and_suffix_hosts_before_ports() {
        assert_eq!(validate_hint(b"example", true, true, b"bad", b"").error, HintError::InvalidSuffix);
        assert_eq!(validate_hint(b"", false, false, b"0", b"").error, HintError::InvalidHost);
        let hint = validate_hint(b".a", false, true, b"+00001", b"65535");
        assert_eq!(hint.error, HintError::None);
        assert_eq!((hint.port, hint.alternate), (1, 65535));
        for s in
            [b"".as_slice(), b" 1", b"1 ", b"++1", b"\xff", b"1\0", b"2147483648", b"-2147483649"]
        {
            assert_eq!(validate_hint(b"x", true, false, s, b"1").error, HintError::ParsePort);
            assert_eq!(validate_hint(b"x", true, false, b"1", s).error, HintError::ParseAlternate);
        }
        for s in [b"-2147483648".as_slice(), b"-1", b"-0", b"0", b"65536", b"2147483647"] {
            assert_eq!(validate_hint(b"x", true, false, s, b"1").error, HintError::PortRange);
            assert_eq!(validate_hint(b"x", true, false, b"1", s).error, HintError::AlternateRange);
        }
    }

    #[test]
    fn suffixes_are_label_bound_port_specific_and_most_specific_first() {
        let mut h = new_hints();
        h.set(b".a.test", 443, 1, true);
        h.set(b".b.a.test", 443, 2, true);
        h.set(b"x.b.a.test", 443, 3, false);
        h.set(b"x.b.a.test", 443, 4, false);
        assert_eq!(h.lookup(b"x.b.a.test", 443), Some(4));
        assert_eq!(h.lookup(b"y.b.a.test", 443), Some(2));
        assert_eq!(h.lookup(b"b.a.test", 443), Some(1));
        assert_eq!(h.lookup(b"a.test", 443), None);
        assert_eq!(h.lookup(b"other-a.test", 443), None);
        assert_eq!(h.lookup(b"x.b.a.test", 8443), None);
    }

    #[test]
    fn filtered_live_records_and_hints_are_terminal() {
        let mut h = new_hints();
        h.set(b"a", 443, 1443, false);
        h.set_default(true);
        assert_eq!(h.after_cache(Source::Origin, true, true, b"a", 443).source, Source::Done);
        assert_eq!(h.after_cache(Source::Origin, false, true, b"a", 443).port, 1443);
        assert_eq!(h.after_cache(Source::Origin, false, true, b"b", 443).source, Source::Canonical);
        assert_eq!(h.after_cache(Source::Canonical, true, true, b"b", 443).source, Source::Done);
        assert_eq!(h.after_cache(Source::Canonical, false, true, b"b", 443).port, 443);
        assert_eq!(h.after_cache(Source::Canonical, false, true, b"b", 0).source, Source::Done);
        assert_eq!(h.after_cache(Source::Origin, false, false, b"a", 443).source, Source::Done);
        assert_eq!(h.after_cache(Source::Canonical, false, true, b"", 443).source, Source::Done);
        for host in [b"".as_slice(), b"a"] {
            assert_eq!(consider(Source::Origin, false, true, true, host, b"a"), Disposition::Suppress);
            assert_eq!(consider(Source::Origin, false, false, true, host, b"a"), Disposition::Use);
            assert_eq!(consider(Source::Canonical, false, true, true, host, b"a"), Disposition::CheckBroken);
            assert_eq!(consider(Source::Canonical, true, true, true, host, b"a"), Disposition::Expire);
        }
    }

    #[test]
    fn preference_thresholds_and_broken_delay_edges() {
        for (old, new, changed) in [
            (10, 5, false),
            (10, 4, true),
            (10, 20, false),
            (10, 21, true),
            (i64::MAX, i64::MAX, false),
            (i64::MIN, i64::MIN, false),
            (0, 0, false),
            (-1, -1, true),
        ] {
            assert_eq!(persist_change(old, new, true, true), changed);
            assert!(persist_change(old, new, false, true));
            assert!(persist_change(old, new, true, false));
        }
        assert_eq!(broken_delay(0, -1, 0, true), 1_000_000);
        assert_eq!(broken_delay(0, i64::MAX, 0, false), 300_000_000);
        assert_eq!(broken_delay(1, 2_500_000, i64::MAX, true), 5_000_000);
        assert_eq!(broken_delay(1, 2_500_000, i64::MAX, false), 300_000_000);
        assert_eq!(broken_delay(2, 1, 3_000_000, true), 3_000_000);
        assert_eq!(broken_delay(i32::MAX, 1, i64::MAX, true), 1_000_000 << 18);
        assert_eq!(broken_delay(19, 1, i64::MAX, false), 300_000_000 << 17);
    }
}
