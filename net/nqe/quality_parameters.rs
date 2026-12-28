// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::quality_parameters")]
mod ffi {
    struct Variation<'a> {
        name: &'a [u8],
        value: &'a [u8],
        float_value: f64,
        has_float_value: bool,
    }

    #[derive(Clone, Copy)]
    struct Metrics {
        http_rtt_ms: i64,
        transport_rtt_ms: i64,
        downstream_kbps: i32,
    }

    struct Configuration {
        throughput_min_requests_in_flight: usize,
        throughput_min_transfer_size_bits: i64,
        throughput_hanging_requests_cwnd_size_multiplier: f64,
        weight_multiplier_per_second: f64,
        forced_effective_type: i32,
        force_slow_2g_on_cellular: bool,
        persistent_cache_reading_enabled: bool,
        min_socket_watcher_notification_interval_ms: i64,
        lower_bound_http_rtt_transport_rtt_multiplier: f64,
        upper_bound_http_rtt_endtoend_rtt_multiplier: f64,
        hanging_request_http_rtt_upper_bound_transport_rtt_multiplier: i32,
        hanging_request_http_rtt_upper_bound_http_rtt_multiplier: i32,
        hanging_request_upper_bound_min_http_rtt_ms: i64,
        http_rtt_transport_rtt_min_count: usize,
        increase_in_transport_rtt_logging_interval_ms: f64,
        recent_time_threshold_ms: f64,
        historical_time_threshold_ms: f64,
        hanging_request_duration_http_rtt_multiplier: i32,
        hanging_request_min_duration_ms: i64,
        add_default_platform_observations: bool,
        socket_watchers_min_notification_interval_ms: i64,
        use_end_to_end_rtt: bool,
        upper_bound_typical_kbps_multiplier: f64,
        adjust_rtt_based_on_rtt_counts: bool,
        valid_forced_effective_type: bool,
        valid_hanging_request_multipliers: bool,
        ordered_thresholds: bool,
        default_observations: [Metrics; 9],
        typical_qualities: [Metrics; 6],
        connection_thresholds: [Metrics; 6],
    }

    extern "Rust" {
        fn effective_type_name_index(value: i32, deprecated: bool) -> i32;
        fn effective_type_for_name(name: &[u8]) -> i32;
        fn forced_effective_type(forced: i32, cellular_only: bool, connection: i32) -> i32;
        fn min_requests_in_flight(configured: usize, use_small_responses: bool) -> usize;
        fn typical_metrics(value: i32) -> Metrics;
        fn is_floating_param(name: &[u8]) -> bool;
        fn calculate_configuration(
            variations: &[Variation<'_>],
            published_thresholds_ms: &[i64],
        ) -> Configuration;
    }
}

use ffi::{Configuration, Metrics, Variation};

const UNSET_TYPE: i32 = -1;
const UNKNOWN: usize = 0;
const SLOW_2G: usize = 2;
const THREE_G: usize = 4;
const EFFECTIVE_NAMES: [&str; 7] = ["Unknown", "Offline", "Slow-2G", "2G", "3G", "4G", "Slow2G"];
const DEPRECATED_SLOW_2G: usize = EFFECTIVE_NAMES.len() - 1;
const EFFECTIVE_COUNT: usize = DEPRECATED_SLOW_2G;

fn effective_type_name_index(value: i32, deprecated: bool) -> i32 {
    if !(0..EFFECTIVE_COUNT as i32).contains(&value) {
        return UNSET_TYPE;
    }
    if deprecated && value == SLOW_2G as i32 {
        return DEPRECATED_SLOW_2G as i32;
    }
    value
}

fn effective_type_for_name(name: &[u8]) -> i32 {
    match EFFECTIVE_NAMES.iter().position(|candidate| candidate.as_bytes() == name) {
        Some(DEPRECATED_SLOW_2G) => SLOW_2G as i32,
        Some(index) => index as i32,
        None => UNSET_TYPE,
    }
}

fn forced_effective_type(forced: i32, cellular_only: bool, connection: i32) -> i32 {
    if forced != UNSET_TYPE {
        return forced;
    }
    // ConnectionType's 2G, 3G, 4G and 5G values.
    if cellular_only && matches!(connection, 3..=5 | 8) {
        return SLOW_2G as i32;
    }
    UNSET_TYPE
}

fn min_requests_in_flight(configured: usize, use_small_responses: bool) -> usize {
    if use_small_responses {
        1
    } else {
        configured
    }
}

const INVALID: i32 = -1;
const INVALID_METRICS: Metrics = metrics(INVALID as i64, INVALID as i64, INVALID);

const fn metrics(http_rtt_ms: i64, transport_rtt_ms: i64, downstream_kbps: i32) -> Metrics {
    Metrics { http_rtt_ms, transport_rtt_ms, downstream_kbps }
}

// ConnectionType order, including 5G, which has no built-in observation.
const DEFAULT_OBSERVATIONS: [(&str, Metrics); 9] = [
    ("Unknown", metrics(115, 55, 1961)),
    ("Ethernet", metrics(90, 33, 1456)),
    ("WiFi", metrics(116, 66, 2658)),
    ("2G", metrics(1726, 1531, 74)),
    ("3G", metrics(273, 209, 749)),
    ("4G", metrics(137, 80, 1708)),
    ("None", metrics(163, 83, 575)),
    ("Bluetooth", metrics(385, 318, 476)),
    ("5G", INVALID_METRICS),
];

const TYPICAL_METRICS: [Metrics; EFFECTIVE_COUNT] = [
    metrics(0, INVALID as i64, 0),
    metrics(0, INVALID as i64, 0),
    metrics(3600, 3000, 40),
    metrics(1800, 1500, 75),
    metrics(450, 400, 400),
    metrics(175, 125, 1600),
];

fn typical_metrics(value: i32) -> Metrics {
    TYPICAL_METRICS[value as usize]
}

const CWND_MULTIPLIER: &str = "throughput_hanging_requests_cwnd_size_multiplier";
const END_TO_END_MULTIPLIER: &str = "upper_bound_http_rtt_endtoend_rtt_multiplier";
const LOGGING_INTERVAL: &str = "increase_in_transport_rtt_logging_interval";
const RECENT_THRESHOLD: &str = "recent_time_threshold";
const HISTORICAL_THRESHOLD: &str = "historical_time_threshold";
const TYPICAL_KBPS_MULTIPLIER: &str = "upper_bound_typical_kbps_multiplier";

fn is_floating_param(name: &[u8]) -> bool {
    [
        CWND_MULTIPLIER,
        END_TO_END_MULTIPLIER,
        LOGGING_INTERVAL,
        RECENT_THRESHOLD,
        HISTORICAL_THRESHOLD,
        TYPICAL_KBPS_MULTIPLIER,
    ]
    .iter()
    .any(|param| param.as_bytes() == name)
}

struct Params<'a, 'b>(&'a [Variation<'b>]);

impl Params<'_, '_> {
    fn find(&self, name: &str) -> Option<&Variation<'_>> {
        self.0.iter().find(|entry| entry.name == name.as_bytes())
    }

    fn bytes(&self, name: &str) -> Option<&[u8]> {
        self.find(name).map(|entry| entry.value)
    }

    fn integer(&self, name: &str) -> Option<i64> {
        std::str::from_utf8(self.bytes(name)?).ok()?.parse().ok()
    }

    fn positive_i32(&self, name: &str) -> Option<i32> {
        let value = i32::try_from(self.integer(name)?).ok()?;
        (value >= 1).then_some(value)
    }

    fn float_or(&self, name: &str, fallback: f64) -> f64 {
        self.find(name)
            .filter(|entry| entry.has_float_value)
            .map_or(fallback, |entry| entry.float_value)
    }

    fn bool_or(&self, name: &str, fallback: bool) -> bool {
        self.bytes(name).map_or(fallback, |value| value == b"true")
    }
}

fn default_observations(params: &Params<'_, '_>) -> [Metrics; 9] {
    DEFAULT_OBSERVATIONS.map(|(name, fallback)| {
        metrics(
            params
                .positive_i32(&format!("{name}.DefaultMedianRTTMsec"))
                .map_or(fallback.http_rtt_ms, i64::from),
            params
                .positive_i32(&format!("{name}.DefaultMedianTransportRTTMsec"))
                .map_or(fallback.transport_rtt_ms, i64::from),
            params
                .positive_i32(&format!("{name}.DefaultMedianKbps"))
                .unwrap_or(fallback.downstream_kbps),
        )
    })
}

fn connection_thresholds(
    params: &Params<'_, '_>,
    published_thresholds_ms: &[i64],
) -> [Metrics; EFFECTIVE_COUNT] {
    let mut thresholds = [INVALID_METRICS; EFFECTIVE_COUNT];
    // Unknown and 4G never take overrides. Offline can take one.
    for index in (UNKNOWN + 1)..=THREE_G {
        let name_index = effective_type_name_index(index as i32, true) as usize;
        let name = EFFECTIVE_NAMES[name_index];
        let fallback =
            if index < SLOW_2G { INVALID as i64 } else { published_thresholds_ms[index] };
        thresholds[index].http_rtt_ms =
            params.integer(&format!("{name}.ThresholdMedianHttpRTTMsec")).unwrap_or(fallback);
    }
    thresholds
}

fn thresholds_are_ordered(thresholds: &[Metrics; EFFECTIVE_COUNT]) -> bool {
    thresholds[..=THREE_G].windows(2).all(|pair| {
        // TimeDelta saturates when converting integer milliseconds to microseconds.
        let previous = pair[0].http_rtt_ms.saturating_mul(1000);
        let current = pair[1].http_rtt_ms.saturating_mul(1000);
        let invalid = i64::from(INVALID) * 1000;
        previous == invalid || current == invalid || current <= previous
    })
}

fn calculate_configuration(
    variations: &[Variation<'_>],
    published_thresholds_ms: &[i64],
) -> Configuration {
    let params = Params(variations);
    let integer_or = |name, fallback| params.integer(name).unwrap_or(fallback);
    let half_life_seconds = params.positive_i32("HalfLifeSeconds").unwrap_or(60);
    let forced_name = params.bytes("force_effective_connection_type").unwrap_or_default();
    let force_slow_2g_on_cellular = forced_name == b"Slow-2G-On-Cellular";
    let forced_effective_type = effective_type_for_name(forced_name);
    let transport_multiplier =
        integer_or("hanging_request_http_rtt_upper_bound_transport_rtt_multiplier", 8) as i32;
    let http_multiplier =
        integer_or("hanging_request_http_rtt_upper_bound_http_rtt_multiplier", 6) as i32;
    let duration_multiplier = integer_or("hanging_request_duration_http_rtt_multiplier", 5) as i32;
    let thresholds = connection_thresholds(&params, published_thresholds_ms);
    let mut typical_qualities = TYPICAL_METRICS;
    typical_qualities[..SLOW_2G].fill(INVALID_METRICS);

    Configuration {
        throughput_min_requests_in_flight: integer_or("throughput_min_requests_in_flight", 5)
            as usize,
        throughput_min_transfer_size_bits: i64::from(integer_or(
            "throughput_min_transfer_size_kilobytes",
            32,
        ) as i32)
            * 8
            * 1000,
        throughput_hanging_requests_cwnd_size_multiplier: params.float_or(CWND_MULTIPLIER, 1.0),
        weight_multiplier_per_second: 0.5_f64.powf(1.0 / f64::from(half_life_seconds)),
        forced_effective_type,
        force_slow_2g_on_cellular,
        persistent_cache_reading_enabled: params.bool_or("persistent_cache_reading_enabled", true),
        min_socket_watcher_notification_interval_ms: integer_or(
            "min_socket_watcher_notification_interval_msec",
            1000,
        ),
        lower_bound_http_rtt_transport_rtt_multiplier: 1.0,
        upper_bound_http_rtt_endtoend_rtt_multiplier: params.float_or(END_TO_END_MULTIPLIER, 3.0),
        hanging_request_http_rtt_upper_bound_transport_rtt_multiplier: transport_multiplier,
        hanging_request_http_rtt_upper_bound_http_rtt_multiplier: http_multiplier,
        hanging_request_upper_bound_min_http_rtt_ms: 500,
        http_rtt_transport_rtt_min_count: integer_or("http_rtt_transport_rtt_min_count", 5)
            as usize,
        increase_in_transport_rtt_logging_interval_ms: params.float_or(LOGGING_INTERVAL, 10000.0),
        recent_time_threshold_ms: params.float_or(RECENT_THRESHOLD, 5000.0),
        historical_time_threshold_ms: params.float_or(HISTORICAL_THRESHOLD, 60000.0),
        hanging_request_duration_http_rtt_multiplier: duration_multiplier,
        hanging_request_min_duration_ms: 3000,
        add_default_platform_observations: params
            .bool_or("add_default_platform_observations", true),
        socket_watchers_min_notification_interval_ms: integer_or(
            "socket_watchers_min_notification_interval_msec",
            200,
        ),
        use_end_to_end_rtt: true,
        upper_bound_typical_kbps_multiplier: params.float_or(TYPICAL_KBPS_MULTIPLIER, 3.5),
        adjust_rtt_based_on_rtt_counts: params.bool_or("adjust_rtt_based_on_rtt_counts", false),
        valid_forced_effective_type: forced_name.is_empty()
            || force_slow_2g_on_cellular
            || forced_effective_type != UNSET_TYPE,
        valid_hanging_request_multipliers: duration_multiplier > 0
            && http_multiplier > 0
            && transport_multiplier >= http_multiplier,
        ordered_thresholds: thresholds_are_ordered(&thresholds),
        default_observations: default_observations(&params),
        typical_qualities,
        connection_thresholds: thresholds,
    }
}
