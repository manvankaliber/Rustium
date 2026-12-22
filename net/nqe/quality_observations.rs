// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::quality_observations")]
mod ffi {
    struct ObservationSample {
        timestamp_us: i64,
        age_seconds: i64,
        value: i32,
        signal_strength: i32,
    }

    struct WeightedSample {
        value: i32,
        weight: f64,
    }

    struct PercentileResult {
        count: usize,
        value: i32,
        total_weight: f64,
        desired_weight: f64,
        samples_to_sort_natively: Vec<WeightedSample>,
    }

    enum InsertionAction {
        Reject,
        Append,
        Insert,
    }

    struct InsertionPlan {
        action: InsertionAction,
        evict_front: bool,
    }

    extern "Rust" {
        fn plan_insertion(
            size: usize,
            capacity: usize,
            timestamp_us: i64,
            oldest_us: i64,
            newest_us: i64,
        ) -> InsertionPlan;
        fn insertion_index(timestamps_us: &[i64], timestamp_us: i64) -> usize;
        fn weighted_percentile(
            samples: &[ObservationSample],
            begin_timestamp_us: i64,
            current_signal_strength: i32,
            percentile: i32,
            weight_multiplier_per_second: f64,
            weight_multiplier_per_signal_level: f64,
        ) -> PercentileResult;
        fn percentile_of_sorted(samples: &[WeightedSample], desired_weight: f64) -> i32;
        fn matching_cache_entry(signals: &[i32], current_signal_strength: i32) -> usize;
        fn oldest_cache_entry(update_times_us: &[i64]) -> usize;
    }
}

use ffi::{InsertionAction, InsertionPlan, ObservationSample, PercentileResult, WeightedSample};

const UNKNOWN_SIGNAL_STRENGTH: i32 = i32::MIN;

fn plan_insertion(
    size: usize,
    capacity: usize,
    timestamp_us: i64,
    oldest_us: i64,
    newest_us: i64,
) -> InsertionPlan {
    let full = size == capacity;
    if full && timestamp_us < oldest_us {
        return InsertionPlan { action: InsertionAction::Reject, evict_front: false };
    }

    let action = if size == 0 || timestamp_us >= newest_us {
        InsertionAction::Append
    } else {
        InsertionAction::Insert
    };
    InsertionPlan { action, evict_front: full }
}

fn insertion_index(timestamps_us: &[i64], timestamp_us: i64) -> usize {
    // New samples follow any existing samples with the same timestamp.
    timestamps_us.partition_point(|&existing| existing <= timestamp_us)
}

fn weighted_percentile(
    samples: &[ObservationSample],
    begin_timestamp_us: i64,
    current_signal_strength: i32,
    percentile: i32,
    weight_multiplier_per_second: f64,
    weight_multiplier_per_signal_level: f64,
) -> PercentileResult {
    let start = samples.partition_point(|sample| sample.timestamp_us < begin_timestamp_us);
    let samples = &samples[start..];
    let weigh = |sample: &ObservationSample| {
        let age_weight = weight_multiplier_per_second.powf(sample.age_seconds as f64);
        let signal_weight = if current_signal_strength >= 0 && sample.signal_strength >= 0 {
            let distance = current_signal_strength.abs_diff(sample.signal_strength);
            weight_multiplier_per_signal_level.powf(f64::from(distance))
        } else {
            1.0
        };
        WeightedSample {
            value: sample.value,
            weight: (age_weight * signal_weight).clamp(f64::MIN_POSITIVE, 1.0),
        }
    };
    let mut weighted: Vec<_> = samples.iter().map(weigh).collect();
    // The total uses chronological order. The running percentile uses value order.
    let total_weight = weighted.iter().fold(0.0, |total, sample| total + sample.weight);
    let desired_weight = (f64::from(percentile) / 100.0) * total_weight;
    weighted.sort_unstable_by_key(|sample| sample.value);

    let mut result = PercentileResult {
        count: weighted.len(),
        value: weighted.last().map_or(0, |sample| sample.value),
        total_weight,
        desired_weight,
        samples_to_sort_natively: Vec::new(),
    };

    // Each positive weight is at most 1. For a prefix of n samples, any two
    // permutations differ by at most two sums' rounding errors. Each sum has
    // at most n additions and each addition incurs at most n * EPSILON error.
    // Use the entire length and a safety margin for the boundary comparison.
    let count = weighted.len() as f64;
    let rounding_margin = 8.0 * count * count * f64::EPSILON;
    let mut cumulative = 0.0;
    let mut order_can_affect_sum = false;
    for group in weighted.chunk_by(|left, right| left.value == right.value) {
        let first = &group[0];
        if first.value == result.value {
            // If no earlier group crosses the threshold, return the highest value.
            break;
        }
        for sample in group {
            order_can_affect_sum |= sample.weight != first.weight;
            cumulative += sample.weight;
        }
        // Checking the end of each group is enough because the weights are
        // positive, and each sample in the group would return the same value.
        if order_can_affect_sum && (cumulative - desired_weight).abs() <= rounding_margin {
            result.samples_to_sort_natively = samples.iter().map(weigh).collect();
            break;
        }
        if cumulative >= desired_weight {
            result.value = first.value;
            break;
        }
    }
    result
}

fn percentile_of_sorted(samples: &[WeightedSample], desired_weight: f64) -> i32 {
    let mut cumulative = 0.0;
    for sample in samples {
        cumulative += sample.weight;
        if cumulative >= desired_weight {
            return sample.value;
        }
    }
    samples.last().map_or(0, |sample| sample.value)
}

fn matching_cache_entry(signals: &[i32], current_signal_strength: i32) -> usize {
    if let Some(exact) = signals.iter().position(|&signal| signal == current_signal_strength) {
        return exact;
    }

    signals
        .iter()
        .enumerate()
        .min_by_key(|&(_, &signal)| {
            if current_signal_strength == UNKNOWN_SIGNAL_STRENGTH {
                // Pick the highest available signal when the current one is unknown.
                i32::MAX.abs_diff(signal)
            } else if signal == UNKNOWN_SIGNAL_STRENGTH {
                i32::MAX as u32
            } else {
                current_signal_strength.abs_diff(signal)
            }
        })
        .map_or(signals.len(), |(index, _)| index)
}

fn oldest_cache_entry(update_times_us: &[i64]) -> usize {
    update_times_us
        .iter()
        .enumerate()
        .min_by_key(|&(_, &timestamp)| timestamp)
        .map_or(update_times_us.len(), |(index, _)| index)
}
