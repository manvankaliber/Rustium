// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/disk_cache/memory/mem_backend_impl.h"

#include <algorithm>
#include <cmath>
#include <functional>
#include <memory>
#include <utility>

#include "base/byte_size.h"
#include "base/feature_list.h"
#include "base/functional/bind.h"
#include "base/logging.h"
#include "base/memory_coordinator/memory_consumer.h"
#include "base/memory_coordinator/memory_coordinator_features.h"
#include "base/memory_coordinator/traits.h"
#include "base/memory_coordinator/utils.h"
#include "base/numerics/safe_conversions.h"
#include "base/system/sys_info.h"
#include "base/task/sequenced_task_runner.h"
#include "base/time/clock.h"
#include "base/types/expected.h"
#include "net/base/net_errors.h"
#include "net/disk_cache/cache_backend_memory_budget.rs.h"
#include "net/disk_cache/cache_util.h"
#include "net/disk_cache/memory/mem_entry_impl.h"

using base::Time;

namespace disk_cache {

namespace {

const int32_t kDefaultInMemoryCacheSize = 10 * 1024 * 1024;
const int32_t kMaxMemoryCacheSize = kDefaultInMemoryCacheSize * 5;

int32_t CalculateDefaultMaxSize() {
  // The default max size is based on amount of physical memory of the machine.

  base::ByteSize total_memory = base::SysInfo::AmountOfTotalPhysicalMemory();
  if (total_memory.is_zero()) {
    return kDefaultInMemoryCacheSize;
  }

  // We want to use up to 2% of the computer's memory, with a limit of 50 MB,
  // reached on system with more than 2.5 GB of RAM.
  if (total_memory >= base::MiB(2500)) {
    return kMaxMemoryCacheSize;
  }

  base::ByteSize max_size = total_memory * 2 / 100;
  return base::checked_cast<int32_t>(max_size.InBytes());
}

constexpr base::MemoryConsumerTraits kMemBackendImplTraits(
    // Scales with system RAM up to a cap in the tens of MBs.
    base::MemoryConsumerTraits::EstimatedMemoryUsage::kMedium,
    // Eviction walks the linked list, reading the entries being freed.
    base::MemoryConsumerTraits::ReleaseMemoryDataAccess::kReads,
    // Evicted entries can be re-fetched from network.
    base::MemoryConsumerTraits::InformationRetention::kLossless,
    // Eviction runs inline synchronously.
    base::MemoryConsumerTraits::ExecutionType::kSynchronous);

}  // namespace

struct MemBackendImpl::RustBudget {
  rust::Box<memory_budget::Budget> data = memory_budget::new_budget();
};

MemBackendImpl::MemBackendImpl(net::NetLog* net_log)
    : Backend(net::MEMORY_CACHE),
      budget_(std::make_unique<RustBudget>()),
      net_log_(net_log),
      memory_consumer_registration_(
          "MemBackendImpl",
          kMemBackendImplTraits,
          this,
          base::AsyncMemoryConsumerRegistration::CheckUnregister::kDisabled) {}

MemBackendImpl::~MemBackendImpl() {
  while (!entries_.empty())
    entries_.begin()->second->Doom();

  if (!post_cleanup_callback_.is_null())
    base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE, std::move(post_cleanup_callback_));
}

// static
std::unique_ptr<MemBackendImpl> MemBackendImpl::CreateBackend(
    int64_t max_bytes,
    net::NetLog* net_log) {
  if (max_bytes < 0 || max_bytes > std::numeric_limits<int32_t>::max()) {
    LOG(ERROR) << "Unable to create cache";
    return nullptr;
  }

  auto cache = std::make_unique<MemBackendImpl>(net_log);

  // `max_bytes` is guaranteed to fit because of the check above.
  cache->Init(base::checked_cast<int32_t>(max_bytes));

  return cache;
}

int64_t MemBackendImpl::MaxFileSize() const {
  return budget_->data->baseline() / 8;
}

size_t MemBackendImpl::OnEntryInserted(MemEntryImpl* entry) {
  const size_t id =
      budget_->data->insert(entry->parent() ? entry->parent()->index_id_ : 0);
  CHECK(entries_by_id_.try_emplace(id, entry).second);
  return id;
}

void MemBackendImpl::OnEntryUpdated(MemEntryImpl* entry) {
  budget_->data->touch(entry->index_id_);
}

void MemBackendImpl::OnEntryDoomed(MemEntryImpl* entry) {
  if (entry->type() == MemEntryImpl::EntryType::kParent) {
    entries_.erase(entry->key());
  }
  budget_->data->remove(entry->index_id_);
  CHECK_EQ(entries_by_id_.erase(entry->index_id_), 1u);
}

void MemBackendImpl::ModifyStorageSize(int32_t delta) {
  budget_->data->modify(delta);
  if (delta > 0) {
    EvictIfNeeded();
  }
}

bool MemBackendImpl::HasExceededStorageSize() const {
  return budget_->data->over_limit();
}

void MemBackendImpl::SetPostCleanupCallback(base::OnceClosure cb) {
  DCHECK(post_cleanup_callback_.is_null());
  post_cleanup_callback_ = std::move(cb);
}

// static
base::Time MemBackendImpl::Now(const base::WeakPtr<MemBackendImpl>& self) {
  MemBackendImpl* instance = self.get();
  if (instance && instance->custom_clock_for_testing_)
    return instance->custom_clock_for_testing_->Now();
  return Time::Now();
}

void MemBackendImpl::SetClockForTesting(base::Clock* clock) {
  custom_clock_for_testing_ = clock;
}

base::expected<int32_t, net::Error> MemBackendImpl::GetEntryCount(
    GetEntryCountCallback callback) const {
  return base::ok(static_cast<int32_t>(entries_.size()));
}

EntryResult MemBackendImpl::OpenOrCreateEntry(const std::string& key,
                                              net::RequestPriority priority,
                                              EntryResultCallback callback) {
  EntryResult result = OpenEntry(key, priority, EntryResultCallback());
  if (result.net_error() == net::OK)
    return result;

  // Key was not opened, try creating it instead.
  return CreateEntry(key, priority, EntryResultCallback());
}

EntryResult MemBackendImpl::OpenEntry(const std::string& key,
                                      net::RequestPriority request_priority,
                                      EntryResultCallback callback) {
  auto it = entries_.find(key);
  if (it == entries_.end())
    return EntryResult::MakeError(net::ERR_FAILED);

  it->second->Open();

  return EntryResult::MakeOpened(it->second);
}

EntryResult MemBackendImpl::CreateEntry(const std::string& key,
                                        net::RequestPriority request_priority,
                                        EntryResultCallback callback) {
  std::pair<EntryMap::iterator, bool> create_result =
      entries_.insert(EntryMap::value_type(key, nullptr));
  const bool did_insert = create_result.second;
  if (!did_insert)
    return EntryResult::MakeError(net::ERR_FAILED);

  MemEntryImpl* cache_entry =
      new MemEntryImpl(weak_factory_.GetWeakPtr(), key, net_log_);
  create_result.first->second = cache_entry;
  return EntryResult::MakeCreated(cache_entry);
}

net::Error MemBackendImpl::DoomEntry(const std::string& key,
                                     net::RequestPriority priority,
                                     CompletionOnceCallback callback) {
  auto it = entries_.find(key);
  if (it == entries_.end())
    return net::ERR_FAILED;

  it->second->Doom();
  return net::OK;
}

net::Error MemBackendImpl::DoomAllEntries(CompletionOnceCallback callback) {
  return DoomEntriesBetween(Time(), Time(), std::move(callback));
}

net::Error MemBackendImpl::DoomEntriesBetween(Time initial_time,
                                              Time end_time,
                                              CompletionOnceCallback callback) {
  if (end_time.is_null())
    end_time = Time::Max();
  DCHECK_GE(end_time, initial_time);

  for (size_t id : budget_->data->traversal(/*skip_children=*/true)) {
    const auto candidate = entries_by_id_.find(id);
    // A prior parent doom may have removed this child.
    if (candidate == entries_by_id_.end()) {
      continue;
    }
    MemEntryImpl* entry = candidate->second;
    if (entry->GetLastUsed() >= initial_time &&
        entry->GetLastUsed() < end_time) {
      entry->Doom();
    }
  }

  return net::OK;
}

net::Error MemBackendImpl::DoomEntriesSince(Time initial_time,
                                            CompletionOnceCallback callback) {
  return DoomEntriesBetween(initial_time, Time::Max(), std::move(callback));
}

int64_t MemBackendImpl::CalculateSizeOfAllEntries(
    Int64CompletionOnceCallback callback) {
  return budget_->data->size();
}

int64_t MemBackendImpl::CalculateSizeOfEntriesBetween(
    base::Time initial_time,
    base::Time end_time,
    Int64CompletionOnceCallback callback) {
  if (end_time.is_null())
    end_time = Time::Max();
  DCHECK_GE(end_time, initial_time);

  int64_t size = 0;
  for (size_t id : budget_->data->traversal(/*skip_children=*/false)) {
    MemEntryImpl* entry = entries_by_id_.at(id);
    if (entry->GetLastUsed() >= initial_time &&
        entry->GetLastUsed() < end_time) {
      size += entry->GetStorageSize();
    }
  }
  return size;
}

class MemBackendImpl::MemIterator final : public Backend::Iterator {
 public:
  explicit MemIterator(base::WeakPtr<MemBackendImpl> backend)
      : backend_(backend) {}

  EntryResult OpenNextEntry(EntryResultCallback callback) override {
    if (!backend_)
      return EntryResult::MakeError(net::ERR_FAILED);

    if (!backend_keys_) {
      backend_keys_ = std::make_unique<Strings>(backend_->entries_.size());
      for (const auto& iter : backend_->entries_)
        backend_keys_->push_back(iter.first);
      current_ = backend_keys_->begin();
    } else {
      current_++;
    }

    while (true) {
      if (current_ == backend_keys_->end()) {
        backend_keys_.reset();
        return EntryResult::MakeError(net::ERR_FAILED);
      }

      const auto& entry_iter = backend_->entries_.find(*current_);
      if (entry_iter == backend_->entries_.end()) {
        // The key is no longer in the cache, move on to the next key.
        current_++;
        continue;
      }

      entry_iter->second->Open();
      return EntryResult::MakeOpened(entry_iter->second);
    }
  }

 private:
  using Strings = std::vector<std::string>;

  base::WeakPtr<MemBackendImpl> backend_;
  std::unique_ptr<Strings> backend_keys_;
  Strings::iterator current_;
};

std::unique_ptr<Backend::Iterator> MemBackendImpl::CreateIterator() {
  return std::make_unique<MemIterator>(weak_factory_.GetWeakPtr());
}

void MemBackendImpl::OnExternalCacheHit(const std::string& key) {
  auto it = entries_.find(key);
  if (it != entries_.end())
    it->second->UpdateStateOnUse();
}

void MemBackendImpl::SetMaxBytes(base::ByteSize max_bytes) {
  budget_->data->set_baseline(
      base::saturated_cast<int32_t>(max_bytes.InBytes()));
  const int32_t limit =
      base::FeatureList::IsEnabled(base::kStatefulMemoryPressure)
          ? CalculateTargetMemoryLimit()
          : budget_->data->baseline();
  budget_->data->set_current_limit(limit, /*defer_eviction=*/false);
  EvictTill(limit);
}

base::ByteSize MemBackendImpl::GetMaxBytesForTesting() const {
  return base::ByteSize(
      base::checked_cast<uint64_t>(budget_->data->baseline()));
}

void MemBackendImpl::Init(int32_t max_bytes) {
  const int32_t limit = max_bytes ? max_bytes : CalculateDefaultMaxSize();
  budget_->data->set_baseline(limit);
  budget_->data->set_current_limit(limit, /*defer_eviction=*/false);
}

void MemBackendImpl::EvictIfNeeded() {
  if (budget_->data->over_limit()) {
    EvictTill(budget_->data->eviction_target());
  }
}

void MemBackendImpl::EvictTill(int target_size) {
  if (budget_->data->size() <= target_size) {
    return;
  }
  for (size_t id : budget_->data->traversal(/*skip_children=*/true)) {
    if (budget_->data->size() <= target_size) {
      break;
    }
    const auto victim = entries_by_id_.find(id);
    if (victim != entries_by_id_.end() && !victim->second->InUse()) {
      victim->second->Doom();
    }
  }
}

int32_t MemBackendImpl::CalculateTargetMemoryLimit() const {
  if (memory_limit() <= base::MemoryLimit::ModeratePressureThreshold()) {
    // Under moderate pressure or worse, we use linear interpolation to ensure
    // the cache is never completely cleared. We map the [0, 50] memory limit
    // range to [10%, 50%] of max_size_.
    float min = budget_->data->baseline() / 10.0f;
    float max = budget_->data->baseline() / 2.0f;
    return base::checked_cast<int32_t>(
        std::lerp(min, max, memory_limit().ratio() / 0.5));
  }

  return memory_limit().Scale(budget_->data->baseline());
}

void MemBackendImpl::OnUpdateMemoryLimit() {
  if (!base::FeatureList::IsEnabled(base::kStatefulMemoryPressure)) {
    return;
  }
  // IMPORTANT: Ensure no memory is released during this call.
  // By using std::max, we ensure the new limit is at least the current size,
  // preventing growth without triggering immediate eviction.
  budget_->data->set_current_limit(CalculateTargetMemoryLimit(),
                                   /*defer_eviction=*/true);
}

void MemBackendImpl::OnReleaseMemory() {
  if (base::FeatureList::IsEnabled(base::kStatefulMemoryPressure)) {
    // Now we actually evict entries to reach the target size.
    const int32_t limit = CalculateTargetMemoryLimit();
    budget_->data->set_current_limit(limit, /*defer_eviction=*/false);
    EvictTill(limit);
  } else {
    // Stateless behavior, evict to specific limits.
    if (memory_limit() <= base::MemoryLimit::CriticalPressureThreshold()) {
      EvictTill(budget_->data->baseline() / 10);
    } else if (memory_limit() <=
               base::MemoryLimit::ModeratePressureThreshold()) {
      EvictTill(budget_->data->baseline() / 2);
    }
  }
}

}  // namespace disk_cache
