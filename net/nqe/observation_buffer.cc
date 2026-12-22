// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/nqe/observation_buffer.h"

#include <algorithm>
#include <vector>

#include "base/time/default_tick_clock.h"
#include "base/time/time.h"
#include "net/nqe/network_quality_estimator_params.h"
#include "net/nqe/quality_observations.rs.h"
#include "net/nqe/weighted_observation.h"

namespace net::nqe::internal {

ObservationBuffer::ObservationBuffer(
    const NetworkQualityEstimatorParams* params,
    const base::TickClock* tick_clock,
    double weight_multiplier_per_second,
    double weight_multiplier_per_signal_level)
    : params_(params),
      weight_multiplier_per_second_(weight_multiplier_per_second),
      weight_multiplier_per_signal_level_(weight_multiplier_per_signal_level),
      tick_clock_(tick_clock) {
  DCHECK_LT(0u, params_->observation_buffer_size());
  DCHECK_LE(0.0, weight_multiplier_per_second_);
  DCHECK_GE(1.0, weight_multiplier_per_second_);
  DCHECK_LE(0.0, weight_multiplier_per_signal_level_);
  DCHECK_GE(1.0, weight_multiplier_per_signal_level_);
  DCHECK(params_);
  DCHECK(tick_clock_);
}

ObservationBuffer::ObservationBuffer(const ObservationBuffer& other)
    : params_(other.params_),
      weight_multiplier_per_second_(other.weight_multiplier_per_second_),
      weight_multiplier_per_signal_level_(
          other.weight_multiplier_per_signal_level_),
      tick_clock_(other.tick_clock_) {
  DCHECK(other.observations_.empty());
}

ObservationBuffer::~ObservationBuffer() = default;

std::optional<Observation> ObservationBuffer::AddObservation(
    const Observation& observation) {
  DCHECK_LE(observations_.size(), params_->observation_buffer_size());

  DCHECK(observation.signal_strength() == INT32_MIN ||
         (observation.signal_strength() >= 0 &&
          observation.signal_strength() <= 4));

  const auto timestamp_us = [](const Observation& sample) {
    return sample.timestamp().since_origin().InMicroseconds();
  };
  const size_t size = observations_.size();
  const int64_t timestamp = timestamp_us(observation);
  const auto plan = quality_observations::plan_insertion(
      size, Capacity(), timestamp,
      size == 0 ? 0 : timestamp_us(observations_.front()),
      size == 0 ? 0 : timestamp_us(observations_.back()));
  if (plan.action == quality_observations::InsertionAction::Reject) {
    return observation;
  }

  std::optional<Observation> evicted_observation;
  if (plan.evict_front) {
    evicted_observation = observations_.front();
    observations_.pop_front();
  }

  if (plan.action == quality_observations::InsertionAction::Append) {
    observations_.push_back(observation);
  } else {
    std::vector<int64_t> timestamps;
    timestamps.reserve(observations_.size());
    for (const auto& existing : observations_) {
      timestamps.push_back(timestamp_us(existing));
    }
    const size_t index = quality_observations::insertion_index(
        {timestamps.data(), timestamps.size()}, timestamp);
    observations_.insert(observations_.begin() + index, observation);
  }

  DCHECK_LE(observations_.size(), params_->observation_buffer_size());
  return evicted_observation;
}

std::optional<int32_t> ObservationBuffer::GetPercentile(
    base::TimeTicks begin_timestamp,
    int32_t current_signal_strength,
    int percentile,
    size_t* observations_count) const {
  DCHECK(current_signal_strength == INT32_MIN ||
         (current_signal_strength >= 0 && current_signal_strength <= 4));

  DCHECK_GE(Capacity(), Size());
  const base::TimeTicks now = tick_clock_->NowTicks();
  std::vector<quality_observations::ObservationSample> samples;
  samples.reserve(observations_.size());
  for (const auto& observation : observations_) {
    const base::TimeTicks timestamp = observation.timestamp();
    samples.push_back({timestamp.since_origin().InMicroseconds(),
                       (now - timestamp).InSeconds(), observation.value(),
                       observation.signal_strength()});
  }

  auto result = quality_observations::weighted_percentile(
      {samples.data(), samples.size()},
      begin_timestamp.since_origin().InMicroseconds(), current_signal_strength,
      percentile, weight_multiplier_per_second_,
      weight_multiplier_per_signal_level_);
  DCHECK_LE(0.0, result.total_weight);
  DCHECK(result.count == 0 || 0.0 < result.total_weight);
  DCHECK_GE(samples.size(), result.count);
  if (observations_count) {
    *observations_count = result.count;
  }
  if (result.count == 0) {
    return std::nullopt;
  }

  auto& samples_to_sort = result.samples_to_sort_natively;
  if (samples_to_sort.empty()) {
    return result.value;
  }

  // At a rounding boundary the implementation's ordering of equal values can
  // affect the returned percentile. Reproduce that ordering for this case.
  std::vector<WeightedObservation> weighted;
  weighted.reserve(samples_to_sort.size());
  for (const auto& sample : samples_to_sort) {
    weighted.emplace_back(sample.value, sample.weight);
  }
  std::sort(weighted.begin(), weighted.end());
  for (size_t i = 0; i < weighted.size(); ++i) {
    samples_to_sort[i] = {weighted[i].value, weighted[i].weight};
  }
  return quality_observations::percentile_of_sorted(
      {samples_to_sort.data(), samples_to_sort.size()}, result.desired_weight);
}

void ObservationBuffer::RemoveObservationsWithSource(
    const DeletedObservationSources& deleted_observation_sources) {
  base::EraseIf(observations_,
                [deleted_observation_sources](const Observation& observation) {
                  return deleted_observation_sources[static_cast<size_t>(
                      observation.source())];
                });
}

size_t ObservationBuffer::Capacity() const {
  return params_->observation_buffer_size();
}

}  // namespace net::nqe::internal
