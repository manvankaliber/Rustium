// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_SOCKET_TRANSPORT_CLIENT_SOCKET_POOL_SCHEDULING_ORIGINAL_H_
#define NET_SOCKET_TRANSPORT_CLIENT_SOCKET_POOL_SCHEDULING_ORIGINAL_H_

#include <algorithm>
#include <cstddef>
#include <optional>
#include <vector>

#include "net/base/net_errors.h"

namespace transport_oracle {

struct StalledGroup {
  bool eligible;
  int top_priority;
};

// Transcription of the frozen native selection. The input is already in
// GroupId map order with eligibility evaluated by the native pool.
inline std::optional<size_t> FindTopStalledGroup(
    const std::vector<StalledGroup>& groups) {
  std::optional<size_t> top;
  for (size_t i = 0; i < groups.size(); ++i) {
    if (!groups[i].eligible) {
      continue;
    }
    if (!top || groups[i].top_priority > groups[*top].top_priority) {
      top = i;
    }
  }
  return top;
}

enum class BackupTimerResult { kNoJobs, kStop, kRestart, kCreateJob };

// Original timer-fired policy. The observer stands in for native pool and job
// queries, which must be evaluated in this order and short-circuit.
template <typename Observer>
BackupTimerResult OnBackupTimerFired(Observer& observer) {
  if (observer.JobsEmpty()) {
    return BackupTimerResult::kNoJobs;
  }
  if (observer.HasEstablishedConnection()) {
    return BackupTimerResult::kStop;
  }
  if (observer.PoolCapped() || !observer.HasAvailableSocketSlot() ||
      observer.IsResolvingHost()) {
    return BackupTimerResult::kRestart;
  }
  if (observer.RequestsEmpty()) {
    return BackupTimerResult::kStop;
  }
  return BackupTimerResult::kCreateJob;
}

struct PreconnectRequestResult {
  size_t attempted;
  int log_result;
  int return_result;
  size_t barrier_fill_count;
};

// The supplied results model the request attempts while the group has slots.
inline PreconnectRequestResult RequestSockets(
    size_t num_sockets,
    const std::vector<int>& attempt_results) {
  int rv = net::OK;
  size_t pending_connect_job_count = 0;
  size_t attempted = 0;
  for (int result : attempt_results) {
    ++attempted;
    rv = result;
    if (rv == net::ERR_IO_PENDING) {
      ++pending_connect_job_count;
    }
    if (rv < 0 && rv != net::ERR_IO_PENDING) {
      break;
    }
  }
  if (rv == net::ERR_IO_PENDING) {
    rv = net::OK;
  }
  if (pending_connect_job_count == 0) {
    return {attempted, rv, net::OK, 0};
  }
  return {attempted, rv, net::ERR_IO_PENDING,
          num_sockets - pending_connect_job_count};
}

// The observer stands in for native group access and handle initialization.
// Callers supply a nonempty result vector when propagation is enabled.
template <typename Observer>
bool OnPreconnectComplete(bool enabled,
                          const std::vector<int>& results,
                          Observer& observer) {
  int result = net::OK;
  if (enabled) {
    result = *std::max_element(results.begin(), results.end());
    if (result == net::OK) {
      if (observer.HasActiveSocket() && observer.IdleSocketCount() > 0) {
        int rv = observer.InitHandle();
        if (rv == net::ERR_IO_PENDING) {
          rv = net::ERR_FAILED;
        }
        if (rv != net::OK) {
          observer.ResetHandle();
          result = rv;
        }
      }
    }
  }
  return result == net::OK;
}

}  // namespace transport_oracle

#endif  // NET_SOCKET_TRANSPORT_CLIENT_SOCKET_POOL_SCHEDULING_ORIGINAL_H_
