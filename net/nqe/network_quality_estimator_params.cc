// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/nqe/network_quality_estimator_params.h"

#include <stdint.h>

#include <vector>

#include "base/strings/string_number_conversions.h"
#include "net/base/features.h"
#include "net/nqe/quality_parameters.rs.h"

namespace net {

const char kForceEffectiveConnectionType[] = "force_effective_connection_type";
const char kEffectiveConnectionTypeSlow2GOnCellular[] = "Slow-2G-On-Cellular";

namespace {

using ConnectionType = NetworkChangeNotifier::ConnectionType;
static_assert(ConnectionType::CONNECTION_UNKNOWN == 0 &&
              ConnectionType::CONNECTION_ETHERNET == 1 &&
              ConnectionType::CONNECTION_WIFI == 2 &&
              ConnectionType::CONNECTION_2G == 3 &&
              ConnectionType::CONNECTION_3G == 4 &&
              ConnectionType::CONNECTION_4G == 5 &&
              ConnectionType::CONNECTION_NONE == 6 &&
              ConnectionType::CONNECTION_BLUETOOTH == 7 &&
              ConnectionType::CONNECTION_5G == 8 &&
              ConnectionType::CONNECTION_LAST == 8);

rust::Slice<const uint8_t> AsBytes(const std::string& value) {
  return {reinterpret_cast<const uint8_t*>(value.data()), value.size()};
}

quality_parameters::Configuration CalculateConfiguration(
    const std::map<std::string, std::string>& params) {
  std::vector<quality_parameters::Variation> variations;
  variations.reserve(params.size());
  for (const auto& [name, value] : params) {
    auto name_bytes = AsBytes(name);
    double float_value = 0;
    // Keep Chromium's exact decimal-to-double conversion for field trials.
    const bool has_float_value =
        quality_parameters::is_floating_param(name_bytes) &&
        base::StringToDouble(value, &float_value);
    variations.push_back(
        {name_bytes, AsBytes(value), float_value, has_float_value});
  }
  std::array<int64_t, EFFECTIVE_CONNECTION_TYPE_LAST> thresholds;
  for (size_t i = 0; i < thresholds.size(); ++i) {
    thresholds[i] =
        kHttpRttEffectiveConnectionTypeThresholds[i].InMilliseconds();
  }
  return quality_parameters::calculate_configuration(
      rust::Slice<const quality_parameters::Variation>(variations.data(),
                                                       variations.size()),
      rust::Slice<const int64_t>(thresholds.data(), thresholds.size()));
}

std::optional<EffectiveConnectionType> ToEffectiveConnectionType(
    int32_t value) {
  if (value == -1) {
    return std::nullopt;
  }
  return static_cast<EffectiveConnectionType>(value);
}

template <size_t N>
void CopyQualities(const std::array<quality_parameters::Metrics, N>& source,
                   std::array<nqe::internal::NetworkQuality, N>& destination) {
  for (size_t i = 0; i < N; ++i) {
    const auto& metrics = source[i];
    destination[i] = nqe::internal::NetworkQuality(
        base::Milliseconds(metrics.http_rtt_ms),
        base::Milliseconds(metrics.transport_rtt_ms), metrics.downstream_kbps);
  }
}

}  // namespace

NetworkQualityEstimatorParams::NetworkQualityEstimatorParams(
    const std::map<std::string, std::string>& params)
    : NetworkQualityEstimatorParams(CalculateConfiguration(params)) {}

NetworkQualityEstimatorParams::NetworkQualityEstimatorParams(
    const quality_parameters::Configuration& config)
    : throughput_min_requests_in_flight_(
          config.throughput_min_requests_in_flight),
      throughput_min_transfer_size_bits_(
          config.throughput_min_transfer_size_bits),
      throughput_hanging_requests_cwnd_size_multiplier_(
          config.throughput_hanging_requests_cwnd_size_multiplier),
      weight_multiplier_per_second_(config.weight_multiplier_per_second),
      forced_effective_connection_type_(
          ToEffectiveConnectionType(config.forced_effective_type)),
      forced_effective_connection_type_on_cellular_only_(
          config.force_slow_2g_on_cellular),
      persistent_cache_reading_enabled_(
          config.persistent_cache_reading_enabled),
      min_socket_watcher_notification_interval_(base::Milliseconds(
          config.min_socket_watcher_notification_interval_ms)),
      lower_bound_http_rtt_transport_rtt_multiplier_(
          config.lower_bound_http_rtt_transport_rtt_multiplier),
      upper_bound_http_rtt_endtoend_rtt_multiplier_(
          config.upper_bound_http_rtt_endtoend_rtt_multiplier),
      hanging_request_http_rtt_upper_bound_transport_rtt_multiplier_(
          config.hanging_request_http_rtt_upper_bound_transport_rtt_multiplier),
      hanging_request_http_rtt_upper_bound_http_rtt_multiplier_(
          config.hanging_request_http_rtt_upper_bound_http_rtt_multiplier),
      hanging_request_upper_bound_min_http_rtt_(base::Milliseconds(
          config.hanging_request_upper_bound_min_http_rtt_ms)),
      http_rtt_transport_rtt_min_count_(
          config.http_rtt_transport_rtt_min_count),
      increase_in_transport_rtt_logging_interval_(base::Milliseconds(
          config.increase_in_transport_rtt_logging_interval_ms)),
      recent_time_threshold_(
          base::Milliseconds(config.recent_time_threshold_ms)),
      historical_time_threshold_(
          base::Milliseconds(config.historical_time_threshold_ms)),
      hanging_request_duration_http_rtt_multiplier_(
          config.hanging_request_duration_http_rtt_multiplier),
      hanging_request_min_duration_(
          base::Milliseconds(config.hanging_request_min_duration_ms)),
      add_default_platform_observations_(
          config.add_default_platform_observations),
      count_new_observations_received_compute_ect_(
          features::kCountNewObservationsReceivedComputeEct.Get()),
      observation_buffer_size_(features::kObservationBufferSize.Get()),
      socket_watchers_min_notification_interval_(base::Milliseconds(
          config.socket_watchers_min_notification_interval_ms)),
      use_end_to_end_rtt_(config.use_end_to_end_rtt),
      upper_bound_typical_kbps_multiplier_(
          config.upper_bound_typical_kbps_multiplier),
      adjust_rtt_based_on_rtt_counts_(config.adjust_rtt_based_on_rtt_counts) {
  DCHECK(config.valid_forced_effective_type);
  DCHECK(config.valid_hanging_request_multipliers);
  CopyQualities(config.default_observations, default_observations_);
  CopyQualities(config.typical_qualities, typical_network_quality_);
  CopyQualities(config.connection_thresholds, connection_thresholds_);
  DCHECK(config.ordered_thresholds);
}

NetworkQualityEstimatorParams::~NetworkQualityEstimatorParams() = default;

void NetworkQualityEstimatorParams::SetUseSmallResponsesForTesting(
    bool use_small_responses) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  use_small_responses_ = use_small_responses;
}

bool NetworkQualityEstimatorParams::use_small_responses() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return use_small_responses_;
}

// static
base::TimeDelta NetworkQualityEstimatorParams::GetDefaultTypicalHttpRtt(
    EffectiveConnectionType effective_connection_type) {
  return base::Milliseconds(
      quality_parameters::typical_metrics(effective_connection_type)
          .http_rtt_ms);
}

// static
int32_t NetworkQualityEstimatorParams::GetDefaultTypicalDownlinkKbps(
    EffectiveConnectionType effective_connection_type) {
  return quality_parameters::typical_metrics(effective_connection_type)
      .downstream_kbps;
}

void NetworkQualityEstimatorParams::SetForcedEffectiveConnectionTypeForTesting(
    EffectiveConnectionType type) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  DCHECK(!forced_effective_connection_type_on_cellular_only_);
  forced_effective_connection_type_ = type;
}

std::optional<EffectiveConnectionType>
NetworkQualityEstimatorParams::GetForcedEffectiveConnectionType(
    NetworkChangeNotifier::ConnectionType connection_type) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  const int32_t forced_type = forced_effective_connection_type_
                                  ? *forced_effective_connection_type_
                                  : -1;
  return ToEffectiveConnectionType(quality_parameters::forced_effective_type(
      forced_type, forced_effective_connection_type_on_cellular_only_,
      connection_type));
}

size_t NetworkQualityEstimatorParams::throughput_min_requests_in_flight()
    const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);

  return quality_parameters::min_requests_in_flight(
      throughput_min_requests_in_flight_, use_small_responses_);
}

int64_t NetworkQualityEstimatorParams::GetThroughputMinTransferSizeBits()
    const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return throughput_min_transfer_size_bits_;
}

const nqe::internal::NetworkQuality&
NetworkQualityEstimatorParams::DefaultObservation(
    NetworkChangeNotifier::ConnectionType type) const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return default_observations_[type];
}

const nqe::internal::NetworkQuality&
NetworkQualityEstimatorParams::TypicalNetworkQuality(
    EffectiveConnectionType type) const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return typical_network_quality_[type];
}

const nqe::internal::NetworkQuality&
NetworkQualityEstimatorParams::ConnectionThreshold(
    EffectiveConnectionType type) const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return connection_thresholds_[type];
}

}  // namespace net
