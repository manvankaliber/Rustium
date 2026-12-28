// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/websocket_endpoint_lock_manager.h"

#include <memory>
#include <utility>

#include "base/check.h"
#include "base/check_op.h"
#include "base/feature_list.h"
#include "base/functional/bind.h"
#include "base/functional/callback.h"
#include "base/location.h"
#include "base/logging.h"
#include "base/task/single_thread_task_runner.h"
#include "net/base/features.h"
#include "net/base/net_errors.h"
#include "net/socket/websocket_endpoint_state.rs.h"

namespace net {

namespace {

// This delay prevents DoS attacks.
// TODO(ricea): Replace this with randomised truncated exponential backoff.
// See crbug.com/377613.
const int kUnlockDelayInMs = 10;

NetworkAnonymizationKey SanitizeNak(const NetworkAnonymizationKey& nak) {
  if (base::FeatureList::IsEnabled(
          features::
              kPartitionWebSocketEndpointLocksByNetworkAnonymizationKey)) {
    return nak;
  }
  return NetworkAnonymizationKey();
}

}  // namespace

struct WebSocketEndpointLockManager::LockInfo::RustState {
  rust::Box<websocket_endpoint::Queue> queue = websocket_endpoint::new_queue();
  std::map<uint64_t, raw_ptr<EndpointLock>> waiters;
};

WebSocketEndpointLockManager::EndpointLock::EndpointLock(
    WebSocketEndpointLockManager* websocket_endpoint_lock_manager,
    const IPEndPoint& endpoint,
    const NetworkAnonymizationKey& network_anonymization_key)
    : websocket_endpoint_lock_manager_(
          websocket_endpoint_lock_manager->weak_factory_.GetWeakPtr()),
      endpoint_(endpoint),
      network_anonymization_key_(SanitizeNak(network_anonymization_key)) {}

WebSocketEndpointLockManager::EndpointLock::~EndpointLock() {
  Reset();
}

void WebSocketEndpointLockManager::EndpointLock::Reset() {
  if (queued_lock_info_) {
    auto& state = *queued_lock_info_->state;
    CHECK(state.queue->cancel(queued_token_));
    CHECK_EQ(1u, state.waiters.erase(queued_token_));
    queued_lock_info_ = nullptr;
    queued_token_ = 0;
  }
  // Release lock if held.
  if (lock_info_) {
    DCHECK(websocket_endpoint_lock_manager_);
    websocket_endpoint_lock_manager_->UnlockEndpointInternal(
        LockKey(endpoint_, network_anonymization_key_), *lock_info_);
  }
  // Destroy bound state only after removing all references from the queue.
  lock_callback_.Reset();
}

int WebSocketEndpointLockManager::EndpointLock::LockEndpoint(
    base::OnceClosure lock_callback) {
  if (!websocket_endpoint_lock_manager_) {
    return ERR_ABORTED;
  }
  DCHECK(!lock_callback_);
  DCHECK(!lock_info_);
  DCHECK(lock_callback);

  int result = websocket_endpoint_lock_manager_->LockEndpoint(
      LockKey(endpoint_, network_anonymization_key_), this);
  if (result == ERR_IO_PENDING) {
    lock_callback_ = std::move(lock_callback);
  }
  return result;
}

void WebSocketEndpointLockManager::EndpointLock::GotEndpointLock() {
  DCHECK(lock_callback_);

  std::move(lock_callback_).Run();
}

WebSocketEndpointLockManager::WebSocketEndpointLockManager()
    : unlock_delay_(base::Milliseconds(kUnlockDelayInMs)) {}

WebSocketEndpointLockManager::~WebSocketEndpointLockManager() {
  DCHECK_EQ(lock_info_map_.size(), pending_unlock_count_);
  // Cancel delayed tasks and detach queued locks before their LockInfo and
  // Rust queue are destroyed. A waiter may outlive the manager, and its
  // callback stays owned by the waiter until the waiter itself is destroyed.
  weak_factory_.InvalidateWeakPtrs();
  for (auto& entry : lock_info_map_) {
    auto& lock_info = entry.second;
    DCHECK(!lock_info.endpoint_lock);
    // Active locks violate the manager's destruction invariant. Also detach
    // them in release builds so their later destruction cannot use freed data.
    if (lock_info.endpoint_lock) {
      ClearLock(lock_info);
    }
    for (auto& [token, waiter] : lock_info.state->waiters) {
      DCHECK_EQ(waiter->queued_lock_info_, &lock_info);
      DCHECK_EQ(waiter->queued_token_, token);
      waiter->queued_lock_info_ = nullptr;
      waiter->queued_token_ = 0;
    }
  }
}

void WebSocketEndpointLockManager::UnlockEndpoint(
    const IPEndPoint& endpoint,
    const NetworkAnonymizationKey& network_anonymization_key) {
  LockKey key(endpoint, SanitizeNak(network_anonymization_key));
  auto lock_info_it = lock_info_map_.find(key);
  // Nothing to do if the lock is not held or in the lock delay period.
  // This is not an error.
  if (lock_info_it == lock_info_map_.end() ||
      !lock_info_it->second.endpoint_lock) {
    return;
  }

  UnlockEndpointInternal(key, lock_info_it->second);
}

bool WebSocketEndpointLockManager::IsEmpty() const {
  return lock_info_map_.empty();
}

base::TimeDelta WebSocketEndpointLockManager::SetUnlockDelayForTesting(
    base::TimeDelta new_delay) {
  base::TimeDelta old_delay = unlock_delay_;
  unlock_delay_ = new_delay;
  return old_delay;
}

WebSocketEndpointLockManager::LockInfo::LockInfo() = default;
WebSocketEndpointLockManager::LockInfo::~LockInfo() {
  DCHECK(!endpoint_lock);
}

WebSocketEndpointLockManager::LockInfo::LockInfo(const LockInfo& rhs)
    : endpoint_lock(rhs.endpoint_lock) {
  DCHECK(!rhs.state);
}

int WebSocketEndpointLockManager::LockEndpoint(const LockKey& key,
                                               EndpointLock* endpoint_lock) {
  LockInfoMap::value_type insert_value(key, LockInfo());
  std::pair<LockInfoMap::iterator, bool> rv =
      lock_info_map_.insert(insert_value);
  LockInfo& lock_info_in_map = rv.first->second;
  if (rv.second) {
    DVLOG(3) << "Locking endpoint " << key.first.ToString() << " NAK "
             << key.second.ToDebugString();
    lock_info_in_map.state = std::make_unique<LockInfo::RustState>();
    // The endpoint is now locked by `endpoint_lock`.
    SetLock(&lock_info_in_map, endpoint_lock);
    return OK;
  }
  DVLOG(3) << "Waiting for endpoint " << key.first.ToString() << " NAK "
           << key.second.ToDebugString();
  auto& state = *lock_info_in_map.state;
  const uint64_t token = state.queue->enqueue();
  CHECK(state.waiters.emplace(token, endpoint_lock).second);
  endpoint_lock->queued_lock_info_ = &lock_info_in_map;
  endpoint_lock->queued_token_ = token;
  return ERR_IO_PENDING;
}

void WebSocketEndpointLockManager::UnlockEndpointInternal(const LockKey& key,
                                                          LockInfo& lock_info) {
  ClearLock(lock_info);
  lock_info.state->queue->begin_delay();
  UnlockEndpointAfterDelay(key);
}

void WebSocketEndpointLockManager::UnlockEndpointAfterDelay(
    const LockKey& key) {
  DVLOG(3) << "Delaying " << unlock_delay_.InMilliseconds()
           << "ms before unlocking endpoint " << key.first.ToString() << " NAK "
           << key.second.ToDebugString();
  ++pending_unlock_count_;
  base::SingleThreadTaskRunner::GetCurrentDefault()->PostDelayedTask(
      FROM_HERE,
      base::BindOnce(&WebSocketEndpointLockManager::DelayedUnlockEndpoint,
                     weak_factory_.GetWeakPtr(), key),
      unlock_delay_);
}

void WebSocketEndpointLockManager::DelayedUnlockEndpoint(const LockKey& key) {
  auto lock_info_it = lock_info_map_.find(key);
  DCHECK_GT(pending_unlock_count_, 0U);
  --pending_unlock_count_;
  if (lock_info_it == lock_info_map_.end())
    return;
  DCHECK(!lock_info_it->second.endpoint_lock);
  auto& state = *lock_info_it->second.state;
  const uint64_t token = state.queue->delayed_unlock();
  if (token == 0) {
    CHECK(state.waiters.empty());
    DVLOG(3) << "Unlocking endpoint " << lock_info_it->first.first.ToString()
             << " NAK " << lock_info_it->first.second.ToDebugString();
    lock_info_map_.erase(lock_info_it);
    return;
  }

  DVLOG(3) << "Unlocking endpoint " << lock_info_it->first.first.ToString()
           << " NAK " << lock_info_it->first.second.ToDebugString()
           << " and activating next waiter";
  auto it = state.waiters.find(token);
  CHECK(it != state.waiters.end());
  EndpointLock* endpoint_lock = it->second;
  SetLock(&lock_info_it->second, endpoint_lock);
  state.waiters.erase(it);
  endpoint_lock->queued_lock_info_ = nullptr;
  endpoint_lock->queued_token_ = 0;
  // The callback may delete the lock or the manager. Do not touch either after
  // it runs, and do not hold a Rust borrow across it.
  endpoint_lock->GotEndpointLock();
}

void WebSocketEndpointLockManager::SetLock(LockInfo* lock_info,
                                           EndpointLock* endpoint_lock) {
  DCHECK(endpoint_lock);
  DCHECK(!lock_info->endpoint_lock);
  DCHECK(!endpoint_lock->lock_info_);

  lock_info->endpoint_lock = endpoint_lock;
  endpoint_lock->lock_info_ = lock_info;
}

void WebSocketEndpointLockManager::ClearLock(LockInfo& lock_info) {
  DCHECK(!lock_info.endpoint_lock ||
         &lock_info == lock_info.endpoint_lock->lock_info_);
  lock_info.endpoint_lock->lock_info_ = nullptr;
  lock_info.endpoint_lock = nullptr;
}

}  // namespace net
