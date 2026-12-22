// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/nqe/network_quality_store.h"

#include <array>
#include <iterator>

#include "base/functional/bind.h"
#include "base/location.h"
#include "base/observer_list.h"
#include "base/task/single_thread_task_runner.h"
#include "net/base/network_change_notifier.h"
#include "net/nqe/quality_observations.rs.h"

namespace net::nqe::internal {

NetworkQualityStore::NetworkQualityStore() {
  static_assert(kMaximumNetworkQualityCacheSize > 0,
                "Size of the network quality cache must be > 0");
  // This limit should not be increased unless the logic for removing the
  // oldest cache entry is rewritten to use a doubly-linked-list LRU queue.
  static_assert(kMaximumNetworkQualityCacheSize <= 20,
                "Size of the network quality cache must <= 20");
}

NetworkQualityStore::~NetworkQualityStore() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
}

void NetworkQualityStore::Add(
    const nqe::internal::NetworkID& network_id,
    const nqe::internal::CachedNetworkQuality& cached_network_quality) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  DCHECK_LE(cached_network_qualities_.size(),
            static_cast<size_t>(kMaximumNetworkQualityCacheSize));

  if (cached_network_quality.effective_connection_type() ==
      EFFECTIVE_CONNECTION_TYPE_UNKNOWN) {
    return;
  }

  // Remove the entry from the map, if it is already present.
  cached_network_qualities_.erase(network_id);

  if (cached_network_qualities_.size() == kMaximumNetworkQualityCacheSize) {
    std::array<int64_t, kMaximumNetworkQualityCacheSize> update_times;
    size_t index = 0;
    for (auto& entry : cached_network_qualities_) {
      update_times[index++] =
          entry.second.last_update_time().since_origin().InMicroseconds();
    }
    const size_t oldest = quality_observations::oldest_cache_entry(
        {update_times.data(), update_times.size()});
    cached_network_qualities_.erase(
        std::next(cached_network_qualities_.begin(), oldest));
  }

  cached_network_qualities_.emplace(network_id, cached_network_quality);
  DCHECK_LE(cached_network_qualities_.size(),
            static_cast<size_t>(kMaximumNetworkQualityCacheSize));

  for (auto& observer : network_qualities_cache_observer_list_) {
    observer.OnChangeInCachedNetworkQuality(network_id, cached_network_quality);
  }
}

bool NetworkQualityStore::GetById(
    const nqe::internal::NetworkID& network_id,
    nqe::internal::CachedNetworkQuality* cached_network_quality) const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);

  // Keep the map iteration order so equally close signals favor the first
  // matching network ID.
  std::array<int32_t, kMaximumNetworkQualityCacheSize> signals;
  std::array<const CachedNetworkQuality*, kMaximumNetworkQualityCacheSize>
      qualities;
  size_t count = 0;
  for (const auto& [id, quality] : cached_network_qualities_) {
    if (network_id.type == id.type && network_id.id == id.id) {
      signals[count] = id.signal_strength;
      qualities[count] = &quality;
      ++count;
    }
  }

  const size_t match = quality_observations::matching_cache_entry(
      {signals.data(), count}, network_id.signal_strength);
  if (match == count) {
    return false;
  }

  DCHECK(network_id.signal_strength == INT32_MIN ||
         network_id.signal_strength >= 0 ||
         network_id.signal_strength == signals[match]);
  *cached_network_quality = *qualities[match];
  return true;
}

void NetworkQualityStore::AddNetworkQualitiesCacheObserver(
    NetworkQualitiesCacheObserver* observer) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  network_qualities_cache_observer_list_.AddObserver(observer);

  // Notify the `observer` on the next message pump since `observer` may not
  // be completely set up for receiving the callbacks.
  base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE,
      base::BindOnce(&NetworkQualityStore::NotifyCacheObserverIfPresent,
                     weak_ptr_factory_.GetWeakPtr(),
                     base::UnsafeDangling(observer)));
}

void NetworkQualityStore::RemoveNetworkQualitiesCacheObserver(
    NetworkQualitiesCacheObserver* observer) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  network_qualities_cache_observer_list_.RemoveObserver(observer);
}

void NetworkQualityStore::NotifyCacheObserverIfPresent(
    MayBeDangling<NetworkQualitiesCacheObserver> observer) const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);

  if (!network_qualities_cache_observer_list_.HasObserver(observer)) {
    return;
  }
  for (const auto& it : cached_network_qualities_) {
    observer->OnChangeInCachedNetworkQuality(it.first, it.second);
  }
}

}  // namespace net::nqe::internal
