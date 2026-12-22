// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_SOCKET_TRANSPORT_CLIENT_SOCKET_POOL_SCHEDULING_FFI_H_
#define NET_SOCKET_TRANSPORT_CLIENT_SOCKET_POOL_SCHEDULING_FFI_H_

#include <stddef.h>
#include <stdint.h>

#include "net/base/net_export.h"

namespace net {

// Private component test/production bridge. -1 means retain prior selection.
NET_EXPORT_PRIVATE int32_t SelectStalledGroupBatch(uint64_t packed,
                                                  uint32_t count,
                                                  int32_t previous);

// Each check requests one native observation. These discriminants are shared
// with transport_client_socket_pool_scheduling_rust.rs.
enum class BackupTimerAction : int32_t {
  kInvalid = -1,
  kCheckEnabled = 0,
  kCheckGroupEmpty = 1,
  kCheckTimerRunning = 2,
  kCheckJobsEmpty = 3,
  kCheckEstablished = 4,
  kCheckPoolCapped = 5,
  kCheckGroupSlot = 6,
  kCheckResolvingHost = 7,
  kCheckRequestsEmpty = 8,
  kStop = 9,
  kArmTimer = 10,
  kCreateJob = 11,
  kNoJobs = 12,
};

NET_EXPORT_PRIVATE BackupTimerAction BackupTimerStep(BackupTimerAction check,
                                                     bool observed);

enum class PreconnectAttemptAction : int32_t {
  kContinue = 0,
  kCountPending = 1,
  kStop = 2,
};

struct PreconnectRequestOutcome {
  int32_t log_result;
  int32_t return_result;
  size_t barrier_fill_count;
};

NET_EXPORT_PRIVATE PreconnectAttemptAction
ClassifyPreconnectAttempt(int32_t result);
NET_EXPORT_PRIVATE PreconnectRequestOutcome
FinishPreconnectRequest(int32_t last_result,
                        size_t num_sockets,
                        size_t pending_count);

enum class PreconnectCompletionAction : int32_t {
  kInvalid = -1,
  kCheckPropagationEnabled = 0,
  kCombineResults = 1,
  kCheckActiveSocket = 2,
  kCheckIdleSockets = 3,
  kInitHandle = 4,
  kSucceed = 5,
  kFail = 6,
};

NET_EXPORT_PRIVATE int32_t CombinePreconnectResults(int32_t accumulated,
                                                    int32_t next);
// The observation is a net error code for kCombineResults and kInitHandle,
// and a boolean for each kCheck action.
NET_EXPORT_PRIVATE PreconnectCompletionAction
PreconnectCompletionStep(PreconnectCompletionAction action, int32_t observed);

}  // namespace net

#endif  // NET_SOCKET_TRANSPORT_CLIENT_SOCKET_POOL_SCHEDULING_FFI_H_
