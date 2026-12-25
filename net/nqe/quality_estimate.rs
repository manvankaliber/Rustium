// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::quality_estimate")]
mod ffi {
    // The adapter checks these values against net::EffectiveConnectionType.
    #[repr(i32)]
    enum Ect {
        Unknown = 0,
        Offline = 1,
        Slow2G = 2,
        TwoG = 3,
        ThreeG = 4,
        FourG = 5,
    }

    // Only sources with special admission or notification behavior are listed.
    #[repr(i32)]
    enum ObservationSource {
        Tcp = 1,
        Quic = 2,
        CachedHttp = 3,
        DefaultHttp = 4,
        CachedTransport = 6,
        DefaultTransport = 7,
    }

    struct RttInputs {
        http_us: i64,
        transport_us: i64,
        end_to_end_us: i64,
        transport_count: usize,
        end_to_end_count: usize,
        min_sample_count: usize,
        lower_bound_multiplier: f64,
        end_to_end_upper_bound_multiplier: f64,
        use_end_to_end: bool,
        adjust_for_sample_counts: bool,
    }

    struct CombinedRtt {
        http_us: i64,
        check_sparse_samples: bool,
    }

    struct HangingRequestPolicy {
        within_end_to_end_limit: bool,
        check_transport: bool,
    }

    struct ObservationPolicy {
        accept: bool,
        from_cache: bool,
        update_socket_notification_time: bool,
    }

    struct RecomputeInputs {
        elapsed_us: i64,
        interval_us: i64,
        connection_changed: bool,
        ect: Ect,
        previous_rtt_count: usize,
        rtt_count: usize,
        previous_throughput_count: usize,
        throughput_count: usize,
        new_rtt_count: usize,
        new_throughput_count: usize,
        new_observation_limit: usize,
    }

    extern "Rust" {
        fn combine_http_rtt(inputs: &RttInputs) -> CombinedRtt;
        fn use_sparse_sample_cap(
            cached_estimate_applied: bool,
            elapsed_since_connection_change_us: i64,
            offline: bool,
        ) -> bool;
        fn cap_http_rtt(http_us: i64, typical_fast_http_us: i64) -> i64;
        fn hanging_request_policy(
            observed_us: i64,
            end_to_end_us: i64,
            use_end_to_end: bool,
            end_to_end_count: usize,
            transport_count: usize,
            min_sample_count: usize,
            transport_multiplier: i32,
        ) -> HangingRequestPolicy;
        fn within_rtt_limit(observed_us: i64, estimated_us: i64, multiplier: i32) -> bool;
        fn is_hanging_from_http_rtt(
            observed_us: i64,
            estimated_us: i64,
            multiplier: i32,
            min_http_us: i64,
        ) -> bool;
        fn special_ect(offline: bool, disable_offline_check: bool, report_slow_wifi: bool) -> Ect;
        fn classify_http_rtt(http_us: i64, thresholds_us: &[i64]) -> Ect;
        fn should_clamp_throughput(ect: Ect, multiplier: f64) -> bool;
        fn clamp_throughput(kbps: i32, typical_kbps: i32, multiplier: f64) -> i32;
        fn should_recompute(inputs: &RecomputeInputs) -> bool;
        fn observation_policy(
            source: ObservationSource,
            cached_estimate: bool,
        ) -> ObservationPolicy;
        fn request_provides_rtt(
            use_localhost: bool,
            is_private: bool,
            has_response_time: bool,
            was_cached: bool,
            started_on_current_network: bool,
            is_get: bool,
        ) -> bool;
    }
}

use ffi::{
    CombinedRtt, Ect, HangingRequestPolicy, ObservationPolicy, ObservationSource, RecomputeInputs,
    RttInputs,
};

// nqe::internal::InvalidRTT() is one negative millisecond.
const INVALID_RTT_US: i64 = -1_000;
const RECENT_CONNECTION_CHANGE_US: i64 = 60_000_000;

fn scaled_rtt(rtt_us: i64, multiplier: f64) -> i64 {
    // TimeDelta multiplication truncates fractional microseconds and saturates.
    (rtt_us as f64 * multiplier) as i64
}

fn combine_http_rtt(inputs: &RttInputs) -> CombinedRtt {
    let mut http_us = inputs.http_us;
    let transport_ready = inputs.transport_count >= inputs.min_sample_count;
    let end_to_end_ready = inputs.end_to_end_count >= inputs.min_sample_count;
    let use_end_to_end =
        inputs.use_end_to_end && inputs.end_to_end_us != INVALID_RTT_US && end_to_end_ready;

    if http_us != INVALID_RTT_US
        && inputs.transport_us != INVALID_RTT_US
        && transport_ready
        && inputs.lower_bound_multiplier > 0.0
    {
        http_us = http_us.max(scaled_rtt(inputs.transport_us, inputs.lower_bound_multiplier));
    }
    if http_us != INVALID_RTT_US && use_end_to_end && inputs.lower_bound_multiplier > 0.0 {
        http_us = http_us.max(scaled_rtt(inputs.end_to_end_us, inputs.lower_bound_multiplier));
    }
    if http_us != INVALID_RTT_US && use_end_to_end && inputs.end_to_end_upper_bound_multiplier > 0.0
    {
        http_us =
            http_us.min(scaled_rtt(inputs.end_to_end_us, inputs.end_to_end_upper_bound_multiplier));
    }

    CombinedRtt {
        http_us,
        check_sparse_samples: inputs.adjust_for_sample_counts
            && !transport_ready
            && !end_to_end_ready,
    }
}

fn use_sparse_sample_cap(
    cached_estimate_applied: bool,
    elapsed_since_connection_change_us: i64,
    offline: bool,
) -> bool {
    // A recent cached estimate takes precedence over the fast-network cap.
    let has_recent_cache = cached_estimate_applied
        && elapsed_since_connection_change_us <= RECENT_CONNECTION_CHANGE_US;
    !offline && !has_recent_cache
}

fn cap_http_rtt(http_us: i64, typical_fast_http_us: i64) -> i64 {
    http_us.min(typical_fast_http_us)
}

fn hanging_request_policy(
    observed_us: i64,
    end_to_end_us: i64,
    use_end_to_end: bool,
    end_to_end_count: usize,
    transport_count: usize,
    min_sample_count: usize,
    transport_multiplier: i32,
) -> HangingRequestPolicy {
    HangingRequestPolicy {
        within_end_to_end_limit: use_end_to_end
            && end_to_end_us != INVALID_RTT_US
            && end_to_end_count >= min_sample_count
            && transport_multiplier > 0
            && within_rtt_limit(observed_us, end_to_end_us, transport_multiplier),
        check_transport: transport_count >= min_sample_count,
    }
}

fn within_rtt_limit(observed_us: i64, estimated_us: i64, multiplier: i32) -> bool {
    observed_us < estimated_us.saturating_mul(i64::from(multiplier))
}

fn is_hanging_from_http_rtt(
    observed_us: i64,
    estimated_us: i64,
    multiplier: i32,
    min_http_us: i64,
) -> bool {
    !within_rtt_limit(observed_us, estimated_us, multiplier) && observed_us > min_http_us
}

fn special_ect(offline: bool, disable_offline_check: bool, report_slow_wifi: bool) -> Ect {
    if offline && !disable_offline_check {
        Ect::Offline
    } else if report_slow_wifi {
        Ect::Slow2G
    } else {
        Ect::Unknown
    }
}

fn classify_http_rtt(http_us: i64, thresholds_us: &[i64]) -> Ect {
    if http_us == INVALID_RTT_US {
        return Ect::Unknown;
    }

    // The thresholds start at Offline and run from slowest to fastest.
    for (ect, &threshold_us) in [Ect::Offline, Ect::Slow2G, Ect::TwoG, Ect::ThreeG, Ect::FourG]
        .iter()
        .copied()
        .zip(thresholds_us)
    {
        if threshold_us != INVALID_RTT_US && http_us >= threshold_us {
            return ect;
        }
    }
    Ect::FourG
}

fn should_clamp_throughput(ect: Ect, multiplier: f64) -> bool {
    !matches!(ect, Ect::Unknown | Ect::Offline | Ect::FourG)
        && (multiplier > 0.0 || multiplier.is_nan())
}

fn clamp_throughput(kbps: i32, typical_kbps: i32, multiplier: f64) -> i32 {
    kbps.min((f64::from(typical_kbps) * multiplier) as i32)
}

fn should_recompute(inputs: &RecomputeInputs) -> bool {
    // The sample-growth checks are strict. Time and new-sample checks include
    // the configured threshold.
    inputs.elapsed_us >= inputs.interval_us
        || inputs.connection_changed
        || inputs.ect == Ect::Unknown
        || inputs.previous_rtt_count as f64 * 1.5 < inputs.rtt_count as f64
        || inputs.previous_throughput_count as f64 * 1.5 < inputs.throughput_count as f64
        || inputs.new_rtt_count.wrapping_add(inputs.new_throughput_count)
            >= inputs.new_observation_limit
}

fn observation_policy(source: ObservationSource, cached_estimate: bool) -> ObservationPolicy {
    let is_default =
        matches!(source, ObservationSource::DefaultHttp | ObservationSource::DefaultTransport);
    ObservationPolicy {
        accept: !(cached_estimate && is_default),
        from_cache: matches!(
            source,
            ObservationSource::CachedHttp | ObservationSource::CachedTransport
        ),
        update_socket_notification_time: matches!(
            source,
            ObservationSource::Tcp | ObservationSource::Quic
        ),
    }
}

fn request_provides_rtt(
    use_localhost: bool,
    is_private: bool,
    has_response_time: bool,
    was_cached: bool,
    started_on_current_network: bool,
    is_get: bool,
) -> bool {
    (use_localhost || !is_private)
        && has_response_time
        && !was_cached
        && started_on_current_network
        && is_get
}
