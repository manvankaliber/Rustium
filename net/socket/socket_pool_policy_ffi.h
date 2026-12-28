// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_SOCKET_SOCKET_POOL_POLICY_FFI_H_
#define NET_SOCKET_SOCKET_POOL_POLICY_FFI_H_

#include <stddef.h>
#include <stdint.h>

// The values and layouts below match socket_pool_policy.rs. All object
// ownership, socket operations, and callbacks stay with the native pool.
namespace net::socket_pool_policy {

enum class PoolKind : int32_t {
  kTransport = 0,
  kDirectWebSocket = 1,
  kProxiedWebSocket = 2,
};

struct PoolPlan {
  size_t pool_limit;
  size_t group_limit;
  PoolKind kind;
};

static_assert(offsetof(PoolPlan, kind) == 2 * sizeof(size_t));

enum class Admission : int32_t {
  kConnect = 0,
  kWaitForGroup = 1,
  kWaitForPool = 2,
  kReclaimIdle = 3,
  kStillCapped = 4,
};

enum class CancelJob : int32_t {
  kKeep = 0,
  kRemove = 1,
  kRemoveAndWake = 2,
};

enum class BoundCompletion : int32_t {
  kDeliver = 0,
  kFailWithPendingError = 1,
  kRequeue = 2,
};

extern "C" {
PoolPlan rust_socket_pool_plan(bool direct,
                               bool websocket,
                               size_t soft_cap,
                               size_t proxy_cap,
                               size_t group_limit);
Admission rust_transport_pool_pressure(bool capped, size_t idle);
Admission rust_transport_admission(bool respect_limits,
                                   bool group_has_slot,
                                   bool capped,
                                   size_t idle);
Admission rust_transport_after_reclaim(bool closed, bool capped, size_t idle);
CancelJob rust_transport_cancel_job(size_t jobs,
                                    size_t waiting,
                                    bool cancel_requested,
                                    bool capped);
BoundCompletion rust_transport_bound_completion(bool has_pending_error,
                                                int64_t job_generation,
                                                int64_t group_generation);
}

}  // namespace net::socket_pool_policy

#endif  // NET_SOCKET_SOCKET_POOL_POLICY_FFI_H_
