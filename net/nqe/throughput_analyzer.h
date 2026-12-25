// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_NQE_THROUGHPUT_ANALYZER_H_
#define NET_NQE_THROUGHPUT_ANALYZER_H_

#include <stddef.h>
#include <stdint.h>

#include "base/functional/callback.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/scoped_refptr.h"
#include "base/sequence_checker.h"
#include "base/time/time.h"
#include "net/base/net_export.h"
#include "net/log/net_log_with_source.h"
#include "third_party/rust/cxx/v1/cxx.h"

namespace {
typedef base::RepeatingCallback<void(int32_t)> ThroughputObservationCallback;
}

namespace base {
class SingleThreadTaskRunner;
class TickClock;
}  // namespace base

namespace net {

class NetworkQualityEstimatorParams;
class NetworkQualityEstimator;
class URLRequest;

namespace throughput_policy {
struct Analyzer;
}  // namespace throughput_policy

namespace nqe::internal {

// Makes throughput observations. Polls NetworkActivityMonitor
// (TrafficStats on Android) to count number of bits received over throughput
// observation windows in accordance with the following rules:
// (1) A new window of observation begins any time a URL request header is
//     about to be sent, or a request completes or is destroyed.
// (2) A request is "active" if its headers are sent, but it hasn't completed,
//     and "local" if destined to local host. If at any time during a
//     throughput observation window there is an active, local request, the
//     window is discarded.
// (3) If less than 32KB is received over the network during a window of
//     observation, that window is discarded.
class NET_EXPORT_PRIVATE ThroughputAnalyzer {
 public:
  struct AsyncNotifyStartTransactionInfo {
    base::TimeTicks time;
    int64_t bits_received;
  };

  // `throughput_observation_callback` is called on the `task_runner` when
  // `this` has a new throughput observation.
  // `use_local_host_requests_for_tests` should only be true when testing
  // against local HTTP server and allows the requests to local host to be
  // used for network quality estimation. `use_smaller_responses_for_tests`
  // should only be true when testing, and allows the responses smaller than
  // `kMinTransferSizeInBits` or shorter than
  // `kMinRequestDurationMicroseconds` to be used for network quality
  // estimation.
  // Virtualized for testing.
  ThroughputAnalyzer(
      const NetworkQualityEstimator* network_quality_estimator,
      const NetworkQualityEstimatorParams* params,
      scoped_refptr<base::SingleThreadTaskRunner> task_runner,
      ThroughputObservationCallback throughput_observation_callback,
      const base::TickClock* tick_clock,
      const NetLogWithSource& net_log);

  ThroughputAnalyzer(const ThroughputAnalyzer&) = delete;
  ThroughputAnalyzer& operator=(const ThroughputAnalyzer&) = delete;

  virtual ~ThroughputAnalyzer();

  // Captures the current `tick_clock_` time and the active `GetBitsReceived()`
  // count synchronously. This info will be used by
  // NotifyStartTransaction() later.
  AsyncNotifyStartTransactionInfo CreateAsyncNotifyStartTransactionInfo() const;

  // Notifies `this` that the headers of `request` are about to be sent.
  void NotifyStartTransaction(const URLRequest& request,
                              const AsyncNotifyStartTransactionInfo& info);

  // Notifies `this` that unfiltered bytes have been read for `request`.
  void NotifyBytesRead(const URLRequest& request, const base::TimeTicks& time);

  // Notifies `this` that `request` has completed.
  void NotifyRequestCompleted(const URLRequest& request);

  // Notifies `this` of a change in connection type.
  void OnConnectionTypeChanged();

  // `use_localhost_requests` should only be true when testing against local
  // HTTP server and allows the requests to local host to be used for network
  // quality estimation.
  void SetUseLocalHostRequestsForTesting(bool use_localhost_requests);

  // Returns true if throughput is currently tracked by a throughput
  // observation window.
  bool IsCurrentlyTrackingThroughput() const;

  // Overrides the tick clock used by `this` for testing.
  void SetTickClockForTesting(const base::TickClock* tick_clock);

  // Returns the number of bits received by Chromium so far. The count may not
  // start from zero, so the caller should only look at difference from a prior
  // call. The count is obtained by polling TrafficStats on Android, and
  // net::NetworkActivityMonitor on all other platforms. Virtualized for
  // testing.
  virtual int64_t GetBitsReceived() const;

  // Returns the number of in-flight requests that can be used for computing
  // throughput.
  size_t CountActiveInFlightRequests() const;

 protected:
  // Exposed for testing.
  bool disable_throughput_measurements_for_testing() const;

  // Removes hanging requests from the tracked requests. If any hanging requests
  // are detected to be in-flight, the observation window is ended. Protected
  // for testing.
  void EraseHangingRequests(const URLRequest& request);

  // Returns true if the current throughput observation window is heuristically
  // determined to contain hanging requests.
  bool IsHangingWindow(int64_t bits_received, base::TimeDelta duration) const;

 private:
  void MaybeRecordThroughput();
  void StartObservationWindow();

  // Guaranteed to be non-null during the duration of `this`.
  const raw_ptr<const NetworkQualityEstimator> network_quality_estimator_;

  // Guaranteed to be non-null during the duration of `this`.
  const raw_ptr<const NetworkQualityEstimatorParams> params_;

  scoped_refptr<base::SingleThreadTaskRunner> task_runner_;

  // Called every time a new throughput observation is available.
  ThroughputObservationCallback throughput_observation_callback_;

  // Guaranteed to be non-null during the lifetime of `this`.
  // This isn't a const pointer since SetTickClockForTesting() modifies it.
  raw_ptr<const base::TickClock> tick_clock_;

  rust::Box<throughput_policy::Analyzer> policy_;

  SEQUENCE_CHECKER(sequence_checker_);

  NetLogWithSource net_log_;
};

}  // namespace nqe::internal

}  // namespace net

#endif  // NET_NQE_THROUGHPUT_ANALYZER_H_
