// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/broken_alternative_services.h"

#include <iterator>
#include <ranges>
#include <unordered_map>
#include <utility>
#include <vector>

#include "base/check_op.h"
#include "base/feature_list.h"
#include "base/functional/bind.h"
#include "base/time/tick_clock.h"
#include "base/time/time.h"
#include "net/base/features.h"
#include "net/http/alternative_service_policy.rs.h"

namespace net {

struct BrokenAlternativeServices::ExpirationIndex {
  rust::Box<alternative_service_policy::ExpirationOrder> order =
      alternative_service_policy::new_expiration_order();
  // The last native list node at each expiration. The Rust order indexes
  // distinct deadlines, and native list order breaks ties between services.
  std::unordered_map<int64_t, BrokenAlternativeServiceList::iterator> tails;
};

BrokenAlternativeService::BrokenAlternativeService(
    const AlternativeService& alternative_service,
    const NetworkAnonymizationKey& network_anonymization_key,
    bool use_network_anonymization_key)
    : alternative_service(alternative_service),
      network_anonymization_key(use_network_anonymization_key
                                    ? network_anonymization_key
                                    : NetworkAnonymizationKey()) {}

BrokenAlternativeService::~BrokenAlternativeService() = default;

bool BrokenAlternativeService::operator<(
    const BrokenAlternativeService& other) const {
  return std::tie(alternative_service, network_anonymization_key) <
         std::tie(other.alternative_service, other.network_anonymization_key);
}

BrokenAlternativeServices::BrokenAlternativeServices(
    int max_recently_broken_alternative_service_entries,
    Delegate* delegate,
    const base::TickClock* clock)
    : delegate_(delegate),
      clock_(clock),
      expiration_index_(std::make_unique<ExpirationIndex>()),
      recently_broken_alternative_services_(
          max_recently_broken_alternative_service_entries),
      initial_delay_(
          features::kInitialDelayForBrokenAlternativeServiceParam.Get()),
      max_delay_(features::kMaxDelayForBrokenAlternativeServiceParam.Get()) {
  DCHECK(delegate_);
  DCHECK(clock_);
}

BrokenAlternativeServices::~BrokenAlternativeServices() = default;

void BrokenAlternativeServices::Clear() {
  expiration_timer_.Stop();
  expiration_index_->order->clear_expirations();
  expiration_index_->tails.clear();
  broken_alternative_service_list_.clear();
  broken_alternative_service_map_.clear();
  recently_broken_alternative_services_.Clear();
}

void BrokenAlternativeServices::MarkBrokenUntilDefaultNetworkChanges(
    const BrokenAlternativeService& broken_alternative_service) {
  DCHECK(!broken_alternative_service.alternative_service.host.empty());
  DCHECK_NE(NextProto::kProtoUnknown,
            broken_alternative_service.alternative_service.protocol);

  // The brokenness will expire on the default network change or based on
  // timer.
  broken_alternative_services_on_default_network_.insert(
      broken_alternative_service);
  MarkBrokenImpl(broken_alternative_service);
}

void BrokenAlternativeServices::MarkBroken(
    const BrokenAlternativeService& broken_alternative_service) {
  // The brokenness expires based only on the timer, not on the default network
  // change.
  broken_alternative_services_on_default_network_.erase(
      broken_alternative_service);
  MarkBrokenImpl(broken_alternative_service);
}

void BrokenAlternativeServices::MarkBrokenImpl(
    const BrokenAlternativeService& broken_alternative_service) {
  // Empty host means use host of origin, callers are supposed to substitute.
  DCHECK(!broken_alternative_service.alternative_service.host.empty());
  DCHECK_NE(NextProto::kProtoUnknown,
            broken_alternative_service.alternative_service.protocol);

  auto it =
      recently_broken_alternative_services_.Get(broken_alternative_service);
  const bool was_recently_broken =
      it != recently_broken_alternative_services_.end();
  const int broken_count = was_recently_broken ? it->second : 0;
  DCHECK_GE(broken_count, 0);
  // Read the experiment only on the legacy retry path, where it can change
  // the delay calculation.
  const bool backoff_on_initial_delay =
      exponential_backoff_on_initial_delay_ ||
      (broken_count > 0 &&
       base::FeatureList::IsEnabled(
           features::kInitialDelayForBrokenAlternativeService));
  const auto retry = alternative_service_policy::plan_broken_service_retry(
      broken_count, initial_delay_.InMicroseconds(),
      max_delay_.InMicroseconds(), backoff_on_initial_delay);
  if (was_recently_broken) {
    it->second = retry.next_broken_count;
  } else {
    recently_broken_alternative_services_.Put(broken_alternative_service,
                                              retry.next_broken_count);
  }
  const base::TimeTicks expiration =
      clock_->NowTicks() + base::Microseconds(retry.delay_us);
  // Return if alternative service is already in expiration queue.
  BrokenAlternativeServiceList::iterator list_it;
  if (!AddToBrokenListAndMap(broken_alternative_service, expiration,
                             &list_it)) {
    return;
  }

  // If this is now the first entry in the list (i.e.
  // |broken_alternative_service| is the next alt svc to expire), schedule
  // an expiration task for it.
  if (list_it == broken_alternative_service_list_.begin()) {
    ScheduleBrokenAlternateProtocolMappingsExpiration();
  }
}

void BrokenAlternativeServices::MarkRecentlyBroken(
    const BrokenAlternativeService& broken_alternative_service) {
  DCHECK_NE(NextProto::kProtoUnknown,
            broken_alternative_service.alternative_service.protocol);
  if (recently_broken_alternative_services_.Get(broken_alternative_service) ==
      recently_broken_alternative_services_.end()) {
    recently_broken_alternative_services_.Put(broken_alternative_service, 1);
  }
}

bool BrokenAlternativeServices::IsBroken(
    const BrokenAlternativeService& broken_alternative_service) const {
  // Empty host means use host of origin, callers are supposed to substitute.
  DCHECK(!broken_alternative_service.alternative_service.host.empty());
  return broken_alternative_service_map_.contains(broken_alternative_service);
}

bool BrokenAlternativeServices::IsBroken(
    const BrokenAlternativeService& broken_alternative_service,
    base::TimeTicks* brokenness_expiration) const {
  DCHECK(brokenness_expiration != nullptr);
  // Empty host means use host of origin, callers are supposed to substitute.
  DCHECK(!broken_alternative_service.alternative_service.host.empty());
  auto map_it =
      broken_alternative_service_map_.find(broken_alternative_service);
  if (map_it == broken_alternative_service_map_.end()) {
    return false;
  }
  auto list_it = map_it->second;
  *brokenness_expiration = list_it->second;
  return true;
}

bool BrokenAlternativeServices::WasRecentlyBroken(
    const BrokenAlternativeService& broken_alternative_service) {
  DCHECK(!broken_alternative_service.alternative_service.host.empty());
  return recently_broken_alternative_services_.Get(
             broken_alternative_service) !=
             recently_broken_alternative_services_.end() ||
         broken_alternative_service_map_.contains(broken_alternative_service);
}

void BrokenAlternativeServices::Confirm(
    const BrokenAlternativeService& broken_alternative_service) {
  DCHECK_NE(NextProto::kProtoUnknown,
            broken_alternative_service.alternative_service.protocol);

  // Remove |broken_alternative_service| from
  // |broken_alternative_service_list_|, |broken_alternative_service_map_| and
  // |broken_alternative_services_on_default_network_|.
  auto map_it =
      broken_alternative_service_map_.find(broken_alternative_service);
  if (map_it != broken_alternative_service_map_.end()) {
    EraseBrokenListEntry(map_it);
  }

  auto it =
      recently_broken_alternative_services_.Get(broken_alternative_service);
  if (it != recently_broken_alternative_services_.end()) {
    recently_broken_alternative_services_.Erase(it);
  }

  broken_alternative_services_on_default_network_.erase(
      broken_alternative_service);
}

bool BrokenAlternativeServices::OnDefaultNetworkChanged() {
  bool changed = !broken_alternative_services_on_default_network_.empty();
  for (const auto& broken_alternative_service :
       std::exchange(broken_alternative_services_on_default_network_, {})) {
    Confirm(broken_alternative_service);
  }
  return changed;
}

void BrokenAlternativeServices::SetBrokenAndRecentlyBrokenAlternativeServices(
    std::unique_ptr<BrokenAlternativeServiceList>
        broken_alternative_service_list,
    std::unique_ptr<RecentlyBrokenAlternativeServices>
        recently_broken_alternative_services) {
  DCHECK(broken_alternative_service_list);
  DCHECK(recently_broken_alternative_services);

  // Add |recently_broken_alternative_services| to
  // |recently_broken_alternative_services_|.
  // If an alt-svc already exists, overwrite its broken-count to the one in
  // |recently_broken_alternative_services|.

  recently_broken_alternative_services_.Swap(
      *recently_broken_alternative_services);
  // Add back all existing recently broken alt svcs to cache so they're at
  // front of recency list (LRUCache::Get() does this automatically).
  for (const auto& [service, broken_count] :
       std::views::reverse(*recently_broken_alternative_services)) {
    if (recently_broken_alternative_services_.Get(service) ==
        recently_broken_alternative_services_.end()) {
      recently_broken_alternative_services_.Put(service, broken_count);
    }
  }

  // Append |broken_alternative_service_list| to
  // |broken_alternative_service_list_|
  size_t num_broken_alt_svcs_added = broken_alternative_service_list->size();
  broken_alternative_service_list_.splice(
      broken_alternative_service_list_.begin(),
      *broken_alternative_service_list);
  // For each newly-appended alt svc in |broken_alternative_service_list_|,
  // add an entry to |broken_alternative_service_map_| that points to its
  // list iterator. Also, add an entry for that alt svc in
  // |recently_broken_alternative_services_| if one doesn't exist.
  auto list_it = broken_alternative_service_list_.begin();
  for (size_t i = 0; i < num_broken_alt_svcs_added; ++i) {
    const BrokenAlternativeService& broken_alternative_service = list_it->first;

    auto [map_it, inserted] = broken_alternative_service_map_.try_emplace(
        broken_alternative_service, list_it);
    if (!inserted) {
      // Implies this entry already exists somewhere else in
      // |broken_alternative_service_list_|. Remove the existing entry from
      // |broken_alternative_service_list_|, and update the
      // |broken_alternative_service_map_| entry to point to this list entry
      // instead.
      auto list_existing_entry_it = map_it->second;
      broken_alternative_service_list_.erase(list_existing_entry_it);
      map_it->second = list_it;
    }

    if (recently_broken_alternative_services_.Peek(
            broken_alternative_service) ==
        recently_broken_alternative_services_.end()) {
      recently_broken_alternative_services_.Put(broken_alternative_service, 1);
    }

    ++list_it;
  }

  // Reorder the existing nodes, keeping the map's iterators and preserving
  // the precedence of restored services over live services at equal times.
  std::vector<BrokenAlternativeServiceList::iterator> entries;
  std::vector<int64_t> expiration_times;
  entries.reserve(broken_alternative_service_list_.size());
  expiration_times.reserve(broken_alternative_service_list_.size());
  for (auto entry = broken_alternative_service_list_.begin();
       entry != broken_alternative_service_list_.end(); ++entry) {
    entries.push_back(entry);
    expiration_times.push_back(entry->second.since_origin().InMicroseconds());
  }
  const auto plan = expiration_index_->order->restore_expirations(
      rust::Slice<const int64_t>(expiration_times));
  expiration_index_->tails.clear();
  for (size_t index : plan.order) {
    auto entry = entries[index];
    broken_alternative_service_list_.splice(
        broken_alternative_service_list_.end(),
        broken_alternative_service_list_, entry);
    expiration_index_->tails.insert_or_assign(expiration_times[index], entry);
  }

  if (plan.reschedule) {
    ScheduleBrokenAlternateProtocolMappingsExpiration();
  }
}

void BrokenAlternativeServices::SetDelayParams(
    std::optional<base::TimeDelta> initial_delay,
    std::optional<bool> exponential_backoff_on_initial_delay) {
  // Disallow overriding values when the experiment is enabled.
  if (base::FeatureList::IsEnabled(
          features::kInitialDelayForBrokenAlternativeService)) {
    return;
  }
  if (initial_delay.has_value()) {
    initial_delay_ = initial_delay.value();
  }
  if (exponential_backoff_on_initial_delay.has_value()) {
    exponential_backoff_on_initial_delay_ =
        exponential_backoff_on_initial_delay.value();
  }
}

const BrokenAlternativeServiceList&
BrokenAlternativeServices::broken_alternative_service_list() const {
  return broken_alternative_service_list_;
}

const RecentlyBrokenAlternativeServices&
BrokenAlternativeServices::recently_broken_alternative_services() const {
  return recently_broken_alternative_services_;
}

bool BrokenAlternativeServices::AddToBrokenListAndMap(
    const BrokenAlternativeService& broken_alternative_service,
    base::TimeTicks expiration,
    BrokenAlternativeServiceList::iterator* it) {
  DCHECK(it);

  if (broken_alternative_service_map_.contains(broken_alternative_service)) {
    return false;
  }

  const int64_t expiration_us = expiration.since_origin().InMicroseconds();
  const auto position =
      expiration_index_->order->insert_expiration(expiration_us);
  auto list_it = broken_alternative_service_list_.begin();
  if (position.has_predecessor) {
    list_it = std::next(expiration_index_->tails.at(position.predecessor_us));
  }
  list_it = broken_alternative_service_list_.emplace(
      list_it, broken_alternative_service, expiration);
  expiration_index_->tails.insert_or_assign(expiration_us, list_it);
  broken_alternative_service_map_.emplace(broken_alternative_service, list_it);

  *it = list_it;
  return true;
}

void BrokenAlternativeServices::EraseBrokenListEntry(
    BrokenMap::iterator map_it) {
  auto entry = map_it->second;
  const int64_t expiration_us = entry->second.since_origin().InMicroseconds();
  auto tail = expiration_index_->tails.find(expiration_us);
  DCHECK(tail != expiration_index_->tails.end());
  if (entry == tail->second) {
    if (entry != broken_alternative_service_list_.begin() &&
        std::prev(entry)->second == entry->second) {
      tail->second = std::prev(entry);
    } else {
      expiration_index_->tails.erase(tail);
      expiration_index_->order->remove_expiration(expiration_us);
    }
  }
  broken_alternative_service_list_.erase(entry);
  broken_alternative_service_map_.erase(map_it);
}

void BrokenAlternativeServices::ExpireBrokenAlternateProtocolMappings() {
  const int64_t now_us = clock_->NowTicks().since_origin().InMicroseconds();
  while (expiration_index_->order->has_expired_services(now_us)) {
    auto it = broken_alternative_service_list_.begin();
    delegate_->OnExpireBrokenAlternativeService(
        it->first.alternative_service, it->first.network_anonymization_key);
    EraseBrokenListEntry(broken_alternative_service_map_.find(it->first));
  }

  if (!broken_alternative_service_list_.empty()) {
    ScheduleBrokenAlternateProtocolMappingsExpiration();
  }
}

void BrokenAlternativeServices::
    ScheduleBrokenAlternateProtocolMappingsExpiration() {
  DCHECK(!broken_alternative_service_list_.empty());
  const int64_t now_us = clock_->NowTicks().since_origin().InMicroseconds();
  const base::TimeDelta delay = base::Microseconds(
      expiration_index_->order->next_expiration_delay_us(now_us));
  expiration_timer_.Stop();
  expiration_timer_.Start(
      FROM_HERE, delay,
      base::BindOnce(
          &BrokenAlternativeServices::ExpireBrokenAlternateProtocolMappings,
          weak_ptr_factory_.GetWeakPtr()));
}

}  // namespace net
