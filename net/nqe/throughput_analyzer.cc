// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/nqe/throughput_analyzer.h"

#include "base/functional/bind.h"
#include "base/location.h"
#include "base/task/single_thread_task_runner.h"
#include "base/time/tick_clock.h"
#include "base/time/time.h"
#include "net/base/network_activity_monitor.h"
#include "net/nqe/network_quality_estimator.h"
#include "net/nqe/network_quality_estimator_params.h"
#include "net/nqe/throughput_policy.rs.h"
#include "net/url_request/url_request.h"

namespace net::nqe::internal {

namespace {

int64_t TickMicros(base::TimeTicks ticks) {
  return ticks.since_origin().InMicroseconds();
}

uintptr_t RequestId(const URLRequest& request) {
  return reinterpret_cast<uintptr_t>(&request);
}

throughput_policy::HttpRtt GetHttpRtt(
    const NetworkQualityEstimator& estimator) {
  const auto rtt = estimator.GetHttpRTT();
  return {rtt.has_value(), rtt.value_or(base::TimeDelta()).InMicroseconds()};
}

}  // namespace

ThroughputAnalyzer::ThroughputAnalyzer(
    const NetworkQualityEstimator* network_quality_estimator,
    const NetworkQualityEstimatorParams* params,
    scoped_refptr<base::SingleThreadTaskRunner> task_runner,
    ThroughputObservationCallback throughput_observation_callback,
    const base::TickClock* tick_clock,
    const NetLogWithSource& net_log)
    : network_quality_estimator_(network_quality_estimator),
      params_(params),
      task_runner_(task_runner),
      throughput_observation_callback_(throughput_observation_callback),
      tick_clock_(tick_clock),
      policy_(
          throughput_policy::new_analyzer(TickMicros(tick_clock_->NowTicks()))),
      net_log_(net_log) {
  DCHECK(tick_clock_);
  DCHECK(network_quality_estimator_);
  DCHECK(params_);
  DCHECK(task_runner_);
  DCHECK(!IsCurrentlyTrackingThroughput());
}

ThroughputAnalyzer::~ThroughputAnalyzer() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
}

ThroughputAnalyzer::AsyncNotifyStartTransactionInfo
ThroughputAnalyzer::CreateAsyncNotifyStartTransactionInfo() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return {tick_clock_->NowTicks(), GetBitsReceived()};
}

void ThroughputAnalyzer::StartObservationWindow() {
  const auto start = CreateAsyncNotifyStartTransactionInfo();
  policy_->start_window(TickMicros(start.time), start.bits_received);
}

bool ThroughputAnalyzer::IsCurrentlyTrackingThroughput() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  const bool tracking = policy_->tracking();
  if (tracking) {
    DCHECK_GT(policy_->active_requests(), 0u);
    DCHECK_GE(policy_->active_requests(),
              params_->throughput_min_requests_in_flight());
  }
  return tracking;
}

void ThroughputAnalyzer::SetTickClockForTesting(
    const base::TickClock* tick_clock) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  tick_clock_ = tick_clock;
  DCHECK(tick_clock_);
}

void ThroughputAnalyzer::NotifyStartTransaction(
    const URLRequest& request,
    const AsyncNotifyStartTransactionInfo& info) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (policy_->disabled()) {
    return;
  }

  const bool private_host = network_quality_estimator_->IsPrivateHost(request);
  if (!policy_->prepare_start(RequestId(request), private_host,
                              TickMicros(request.creation_time()),
                              request.method() == "GET")) {
    return;
  }

  EraseHangingRequests(request);
  policy_->track_request(RequestId(request), TickMicros(info.time),
                         info.bits_received,
                         params_->throughput_min_requests_in_flight());
}

void ThroughputAnalyzer::NotifyBytesRead(const URLRequest& request,
                                         const base::TimeTicks& time) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (!policy_->disabled()) {
    EraseHangingRequests(request);
    policy_->bytes_read(RequestId(request), TickMicros(time));
  }
}

void ThroughputAnalyzer::NotifyRequestCompleted(const URLRequest& request) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  const uintptr_t id = RequestId(request);
  if (!policy_->should_complete(id)) {
    return;
  }

  EraseHangingRequests(request);
  MaybeRecordThroughput();
  if (policy_->complete(id, params_->throughput_min_requests_in_flight())) {
    StartObservationWindow();
  }
}

bool ThroughputAnalyzer::IsHangingWindow(int64_t bits_received,
                                         base::TimeDelta duration) const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  const double multiplier =
      params_->throughput_hanging_requests_cwnd_size_multiplier();
  return throughput_policy::should_check_hanging_window(
             duration.InMicroseconds(), params_->use_small_responses(),
             multiplier) &&
         throughput_policy::is_hanging_window(
             bits_received, duration.InMicroseconds(), multiplier,
             GetHttpRtt(*network_quality_estimator_));
}

void ThroughputAnalyzer::MaybeRecordThroughput() {
  if (!IsCurrentlyTrackingThroughput()) {
    return;
  }

  const base::TimeTicks now = tick_clock_->NowTicks();
  const int64_t bits = GetBitsReceived();
  const bool small_responses = params_->use_small_responses();
  const auto sample = policy_->prepare_sample(
      TickMicros(now), bits, small_responses,
      small_responses ? 0 : params_->GetThroughputMinTransferSizeBits(),
      params_->throughput_hanging_requests_cwnd_size_multiplier());
  if (!sample.eligible) {
    return;
  }

  const auto observation = policy_->record_sample(
      sample, sample.check_hanging ? GetHttpRtt(*network_quality_estimator_)
                                   : throughput_policy::HttpRtt{});
  if (!observation.available) {
    return;
  }

  if (policy_->can_start_window(params_->throughput_min_requests_in_flight())) {
    StartObservationWindow();
  }
  task_runner_->PostTask(FROM_HERE,
                         base::BindOnce(throughput_observation_callback_,
                                        observation.downstream_kbps));
}

void ThroughputAnalyzer::OnConnectionTypeChanged() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  policy_->connection_changed();
  policy_->set_connection_time(TickMicros(tick_clock_->NowTicks()));
}

void ThroughputAnalyzer::SetUseLocalHostRequestsForTesting(
    bool use_localhost_requests) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  policy_->set_allow_localhost(use_localhost_requests);
}

int64_t ThroughputAnalyzer::GetBitsReceived() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return activity_monitor::GetBytesReceived() * 8;
}

size_t ThroughputAnalyzer::CountActiveInFlightRequests() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return policy_->active_requests();
}

bool ThroughputAnalyzer::disable_throughput_measurements_for_testing() const {
  return policy_->disabled();
}

void ThroughputAnalyzer::EraseHangingRequests(const URLRequest& request) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  const int multiplier =
      params_->hanging_request_duration_http_rtt_multiplier();
  DCHECK_LT(0, multiplier);

  const base::TimeTicks now = tick_clock_->NowTicks();
  const auto rtt = GetHttpRtt(*network_quality_estimator_);
  policy_->erase_hanging(
      RequestId(request), TickMicros(now), rtt, multiplier,
      params_->hanging_request_min_duration().InMicroseconds());
}

}  // namespace net::nqe::internal
