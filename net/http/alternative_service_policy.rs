// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::BTreeSet;

#[cxx::bridge(namespace = "net::alternative_service_policy")]
mod ffi {
    struct AdvertisementPolicy {
        resolve_quic_version: bool,
        enabled: bool,
    }

    enum QuicAdvertisementDecision {
        TryNextVersion,
        Reject,
        Accept,
    }

    struct ExpirationPosition {
        has_predecessor: bool,
        predecessor_us: i64,
    }

    struct RestorationPlan {
        order: Vec<usize>,
        reschedule: bool,
    }

    struct RetryPlan {
        next_broken_count: i32,
        delay_us: i64,
    }

    extern "Rust" {
        fn classify_advertisement(
            protocol_id: &CxxString,
            http2_enabled: bool,
            quic_enabled: bool,
        ) -> AdvertisementPolicy;
        fn select_quic_version(
            protocol_id: &CxxString,
            version_alpn: &CxxString,
            version_supported: bool,
            quic_enabled: bool,
        ) -> QuicAdvertisementDecision;
        fn plan_broken_service_retry(
            broken_count: i32,
            initial_delay_us: i64,
            max_delay_us: i64,
            backoff_on_initial_delay: bool,
        ) -> RetryPlan;

        type ExpirationOrder;
        fn new_expiration_order() -> Box<ExpirationOrder>;
        fn clear_expirations(self: &mut ExpirationOrder);
        fn insert_expiration(self: &mut ExpirationOrder, expiration_us: i64) -> ExpirationPosition;
        fn remove_expiration(self: &mut ExpirationOrder, expiration_us: i64);
        fn restore_expirations(
            self: &mut ExpirationOrder,
            expiration_times: &[i64],
        ) -> RestorationPlan;
        fn has_expired_services(self: &ExpirationOrder, now_us: i64) -> bool;
        fn next_expiration_delay_us(self: &ExpirationOrder, now_us: i64) -> i64;
    }
}

fn classify_advertisement(
    protocol_id: &cxx::CxxString,
    http2_enabled: bool,
    quic_enabled: bool,
) -> ffi::AdvertisementPolicy {
    match protocol_id.as_bytes() {
        b"h2" => ffi::AdvertisementPolicy { resolve_quic_version: false, enabled: http2_enabled },
        // Legacy QUIC advertisements are ignored even if their ID matches a
        // supported version. Other IDs, including HTTP/1.1, fall through to
        // QUICHE's version lookup before the QUIC feature gate is applied.
        b"quic" | b"hq" => ffi::AdvertisementPolicy { resolve_quic_version: false, enabled: false },
        _ => ffi::AdvertisementPolicy { resolve_quic_version: true, enabled: quic_enabled },
    }
}

fn select_quic_version(
    protocol_id: &cxx::CxxString,
    version_alpn: &cxx::CxxString,
    version_supported: bool,
    quic_enabled: bool,
) -> ffi::QuicAdvertisementDecision {
    use ffi::QuicAdvertisementDecision;

    if protocol_id.as_bytes() != version_alpn.as_bytes() {
        return QuicAdvertisementDecision::TryNextVersion;
    }
    // The first ALPN match ends the lookup, including a match that is rejected.
    if version_supported && quic_enabled {
        QuicAdvertisementDecision::Accept
    } else {
        QuicAdvertisementDecision::Reject
    }
}

const MIN_DELAY_US: i64 = 1_000_000;
const DEFAULT_DELAY_US: i64 = 300_000_000;
const MAX_BACKOFF_SHIFT: i32 = 18;

fn plan_broken_service_retry(
    broken_count: i32,
    initial_delay_us: i64,
    max_delay_us: i64,
    backoff_on_initial_delay: bool,
) -> ffi::RetryPlan {
    let broken_count = broken_count.max(0);
    let next_broken_count = broken_count.saturating_add(1);
    let initial_delay_us = initial_delay_us.clamp(MIN_DELAY_US, DEFAULT_DELAY_US);
    // The first failure uses the clamped initial delay without the retry cap.
    if broken_count == 0 {
        return ffi::RetryPlan { next_broken_count, delay_us: initial_delay_us };
    }
    let shift = broken_count.min(MAX_BACKOFF_SHIFT);
    let retry_delay_us = if backoff_on_initial_delay {
        initial_delay_us * (1_i64 << shift)
    } else {
        DEFAULT_DELAY_US * (1_i64 << (shift - 1))
    };
    ffi::RetryPlan { next_broken_count, delay_us: retry_delay_us.min(max_delay_us) }
}

#[derive(Default)]
struct ExpirationOrder {
    deadlines: BTreeSet<i64>,
}

fn new_expiration_order() -> Box<ExpirationOrder> {
    Box::default()
}

impl ExpirationOrder {
    fn clear_expirations(&mut self) {
        self.deadlines.clear();
    }

    fn insert_expiration(&mut self, expiration_us: i64) -> ffi::ExpirationPosition {
        // Insert after existing entries with the same deadline.
        let predecessor = self.deadlines.range(..=expiration_us).next_back().copied();
        self.deadlines.insert(expiration_us);
        ffi::ExpirationPosition {
            has_predecessor: predecessor.is_some(),
            predecessor_us: predecessor.unwrap_or_default(),
        }
    }

    fn remove_expiration(&mut self, expiration_us: i64) {
        self.deadlines.remove(&expiration_us);
    }

    fn restore_expirations(&mut self, expiration_times: &[i64]) -> ffi::RestorationPlan {
        // Chromium treats an empty queue as TimeTicks::Max() when comparing
        // the time of the next expiration before and after restoring prefs.
        let old_next = self.deadlines.first().copied().unwrap_or(i64::MAX);
        let mut order: Vec<_> = (0..expiration_times.len()).collect();
        order.sort_by_key(|&index| expiration_times[index]);
        self.deadlines = expiration_times.iter().copied().collect();
        let new_next = self.deadlines.first().copied().unwrap_or(i64::MAX);
        ffi::RestorationPlan { order, reschedule: new_next != old_next }
    }

    fn has_expired_services(&self, now_us: i64) -> bool {
        self.deadlines.first().is_some_and(|&expiration_us| expiration_us <= now_us)
    }

    fn next_expiration_delay_us(&self, now_us: i64) -> i64 {
        self.deadlines
            .first()
            .map_or(0, |expiration_us| expiration_us.saturating_sub(now_us).max(0))
    }
}
