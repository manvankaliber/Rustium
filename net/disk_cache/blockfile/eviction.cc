// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// The eviction policy is a very simple pure LRU, so the elements at the end of
// the list are evicted until kCleanUpMargin free space is available. There is
// only one list in use (Rankings::NO_USE), and elements are sent to the front
// of the list whenever they are accessed.

// The new (in-development) eviction policy adds re-use as a factor to evict
// an entry. The story so far:

// Entries are linked on separate lists depending on how often they are used.
// When we see an element for the first time, it goes to the NO_USE list; if
// the object is reused later on, we move it to the LOW_USE list, until it is
// used kHighUse times, at which point it is moved to the HIGH_USE list.
// Whenever an element is evicted, we move it to the DELETED list so that if the
// element is accessed again, we remember the fact that it was already stored
// and maybe in the future we don't evict that element.

// When we have to evict an element, first we try to use the last element from
// the NO_USE list, then we move to the LOW_USE and only then we evict an entry
// from the HIGH_USE. We attempt to keep entries on the cache for at least
// kTargetTime hours (with frequently accessed items stored for longer periods),
// but if we cannot do that, we fall-back to keep each list roughly the same
// size so that we have a chance to see an element again and move it to another
// list.

#include "net/disk_cache/blockfile/eviction.h"

#include <stdint.h>

#include <limits>

#include "base/check_op.h"
#include "base/compiler_specific.h"
#include "base/functional/bind.h"
#include "base/location.h"
#include "base/metrics/histogram_functions.h"
#include "base/metrics/histogram_macros.h"
#include "base/notreached.h"
#include "base/strings/string_util.h"
#include "base/task/single_thread_task_runner.h"
#include "base/time/time.h"
#include "base/trace_event/trace_event.h"
#include "net/disk_cache/blockfile/backend_impl.h"
#include "net/disk_cache/blockfile/disk_format.h"
#include "net/disk_cache/blockfile/entry_impl.h"
#include "net/disk_cache/blockfile/experiments.h"
#include "net/disk_cache/cache_backend_eviction.rs.h"

using base::Time;
using base::TimeTicks;

namespace disk_cache {

// The real initialization happens during Init(), init_ is the only member that
// has to be initialized here.
struct Eviction::RustTrim {
  rust::Box<eviction_policy::TrimState> policy =
      eviction_policy::new_trim_state();
};

Eviction::Eviction() : trim_(std::make_unique<RustTrim>()) {}

Eviction::~Eviction() = default;

void Eviction::Init(BackendImpl* backend) {
  // We grab a bunch of info from the backend to make the code a little cleaner
  // when we're actually doing work.
  backend_ = backend;
  rankings_ = &backend->rankings_;
  header_ = &backend_->data_->header;
  trim_->policy->reset(backend_->max_size_, backend->mask_ + 1);
  new_eviction_ = backend->new_eviction_;
  init_ = true;
}

void Eviction::Stop() {
  // It is possible for the backend initialization to fail, in which case this
  // object was never initialized... and there is nothing to do.
  if (!init_)
    return;

  // We want to stop further evictions, so let's pretend that we are busy from
  // this point on.
  DCHECK(!trim_->policy->trimming());
  trim_->policy->set_trimming(true);
  ptr_factory_.InvalidateWeakPtrs();
}

void Eviction::TrimCache(bool empty) {
  TRACE_EVENT0("disk_cache", "Eviction::TrimCache");
  if (backend_->disabled_ || trim_->policy->trimming()) {
    return;
  }

  if (!empty && !ShouldTrim())
    return PostDelayedTrim();

  if (new_eviction_)
    return TrimCacheV2(empty);

  trim_->policy->set_trimming(true);
  TimeTicks start = TimeTicks::Now();
  Rankings::ScopedRankingsBlock node(rankings_);
  Rankings::ScopedRankingsBlock next(
      rankings_, rankings_->GetPrev(node.get(), Rankings::NO_USE));
  int deleted_entries = 0;
  while ((trim_->policy->wants_more(empty, header_->num_bytes)) && next.get()) {
    // The iterator could be invalidated within EvictEntry().
    if (!next->HasData())
      break;
    node.reset(next.release());
    next.reset(rankings_->GetPrev(node.get(), Rankings::NO_USE));
    if (node->Data()->dirty != backend_->GetCurrentEntryId() || empty) {
      // This entry is not being used by anybody.
      // Do NOT use node as an iterator after this point.
      rankings_->TrackRankingsBlock(node.get(), false);
      if (EvictEntry(node.get(), empty, Rankings::NO_USE) &&
          !trim_->policy->test_mode()) {
        deleted_entries++;
      }

      if (!empty && trim_->policy->test_mode()) {
        break;
      }
    }
    if (eviction_policy::over_work_budget(
            empty, deleted_entries,
            !empty && deleted_entries <= 20
                ? (TimeTicks::Now() - start).InMilliseconds()
                : 0)) {
      base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
          FROM_HERE, base::BindOnce(&Eviction::TrimCache,
                                    ptr_factory_.GetWeakPtr(), false));
      break;
    }
  }

  trim_->policy->set_trimming(false);
  return;
}

void Eviction::UpdateRank(EntryImpl* entry) {
  if (new_eviction_)
    return UpdateRankV2(entry);

  rankings_->UpdateRank(entry->rankings(), GetListForEntry(entry));
}

void Eviction::OnOpenEntry(EntryImpl* entry) {
  if (new_eviction_)
    return OnOpenEntryV2(entry);
}

void Eviction::OnCreateEntry(EntryImpl* entry) {
  if (new_eviction_)
    return OnCreateEntryV2(entry);

  rankings_->Insert(entry->rankings(), GetListForEntry(entry));
}

void Eviction::OnDoomEntry(EntryImpl* entry) {
  if (new_eviction_)
    return OnDoomEntryV2(entry);

  if (entry->LeaveRankingsBehind())
    return;

  rankings_->Remove(entry->rankings(), GetListForEntry(entry), true);
}

void Eviction::OnDestroyEntry(EntryImpl* entry) {
  if (new_eviction_)
    return OnDestroyEntryV2(entry);
}

void Eviction::SetTestMode() {
  trim_->policy->set_test_mode();
}

void Eviction::TrimDeletedList(bool empty) {
  TRACE_EVENT0("disk_cache", "Eviction::TrimDeletedList");

  DCHECK(trim_->policy->test_mode() && new_eviction_);
  TrimDeleted(empty);
}

void Eviction::PostDelayedTrim() {
  if (!trim_->policy->start_delay()) {
    return;
  }
  base::SingleThreadTaskRunner::GetCurrentDefault()->PostDelayedTask(
      FROM_HERE,
      base::BindOnce(&Eviction::DelayedTrim, ptr_factory_.GetWeakPtr()),
      base::Milliseconds(1000));
}

void Eviction::DelayedTrim() {
  if (trim_->policy->finish_delay() && backend_->IsLoaded()) {
    return PostDelayedTrim();
  }

  TrimCache(false);
}

bool Eviction::ShouldTrim() {
  const bool defer =
      trim_->policy->defer_possible(header_->num_bytes) && backend_->IsLoaded();
  return trim_->policy->should_trim(defer);
}

bool Eviction::ShouldTrimDeleted() {
  return trim_->policy->should_trim_deleted(
      header_->num_entries, header_->lru.sizes[Rankings::DELETED]);
}

void Eviction::ReportTrimTimes(EntryImpl* entry) {
  if (trim_->policy->first_eviction()) {
    if (header_->lru.filled)
      return;

    header_->lru.filled = 1;

    if (header_->create_time) {
      // This is the first entry that we have to evict, generate some noise.
      backend_->FirstEviction();
    } else {
      // This is an old file, but we may want more reports from this user so
      // lets save some create_time. Conversion cannot fail here.
      const base::Time time_2009_3_1 =
          base::Time::FromInternalValue(12985574400000000);
      header_->create_time = time_2009_3_1.ToInternalValue();
    }
  }
}

Rankings::List Eviction::GetListForEntry(EntryImpl* entry) {
  return Rankings::NO_USE;
}

bool Eviction::EvictEntry(CacheRankingsBlock* node, bool empty,
                          Rankings::List list) {
  scoped_refptr<EntryImpl> entry = backend_->GetEnumeratedEntry(node, list);
  if (!entry)
    return false;

  ReportTrimTimes(entry.get());
  if (empty || !new_eviction_) {
    entry->DoomImpl();
  } else {
    entry->DeleteEntryData(false);
    EntryStore* info = entry->entry()->Data();
    DCHECK_EQ(ENTRY_NORMAL, info->state);

    rankings_->Remove(entry->rankings(), GetListForEntryV2(entry.get()), true);
    info->state = ENTRY_EVICTED;
    entry->entry()->Store();
    rankings_->Insert(entry->rankings(), Rankings::DELETED);
  }
  if (!empty)
    backend_->OnEvent(Stats::TRIM_ENTRY);

  return true;
}

// -----------------------------------------------------------------------

void Eviction::TrimCacheV2(bool empty) {
  TRACE_EVENT0("disk_cache", "Eviction::TrimCacheV2");

  trim_->policy->set_trimming(true);
  TimeTicks start = TimeTicks::Now();

  std::array<Rankings::ScopedRankingsBlock, kListsToSearch> next;
  int list = Rankings::LAST_ELEMENT;

  // Get a node from each list.
  bool done = false;
  for (int i = 0; i < kListsToSearch; i++) {
    next[i].set_rankings(rankings_);
    if (done)
      continue;
    next[i].reset(rankings_->GetPrev(nullptr, static_cast<Rankings::List>(i)));
    if (!empty && NodeIsOldEnough(next[i].get(), i)) {
      list = static_cast<Rankings::List>(i);
      done = true;
    }
  }

  // If we are not meeting the time targets lets move on to list length.
  if (!empty && Rankings::LAST_ELEMENT == list)
    list = SelectListByLength(next);

  if (empty)
    list = 0;

  Rankings::ScopedRankingsBlock node(rankings_);
  int deleted_entries = 0;

  for (; list < kListsToSearch; list++) {
    while ((trim_->policy->wants_more(empty, header_->num_bytes)) &&
           next[list].get()) {
      // The iterator could be invalidated within EvictEntry().
      if (!next[list]->HasData())
        break;
      node.reset(next[list].release());
      next[list].reset(rankings_->GetPrev(node.get(),
                                          static_cast<Rankings::List>(list)));
      if (node->Data()->dirty != backend_->GetCurrentEntryId() || empty) {
        // This entry is not being used by anybody.
        // Do NOT use node as an iterator after this point.
        rankings_->TrackRankingsBlock(node.get(), false);
        if (!empty) {
          // Eviction algorithm V2 is only used for the HTTP disk cache. These
          // histograms are logged for every stored request, so they use the
          // histogram macros.
          // TODO(crbug.com/433551601): Remove these histograms once issue
          // 433551601 is resolved.
          UMA_HISTOGRAM_EXACT_LINEAR("DiskCache.0.EvictedRank", list,
                                     kListsToSearch);

          const Time used_time =
              Time::FromInternalValue(node->Data()->last_used);
          const base::TimeDelta age = Time::Now() - used_time;
          // For the purposes of this investigation we don't care about old
          // entries getting evicted, so just ignore them so that they don't
          // mess up the averages.
          if (age < base::Days(1)) {
            UMA_HISTOGRAM_CUSTOM_TIMES("DiskCache.0.EvictedAge", age,
                                       base::Milliseconds(1), base::Days(1),
                                       50);
          }
        }
        if (EvictEntry(node.get(), empty, static_cast<Rankings::List>(list)))
          deleted_entries++;

        if (!empty && trim_->policy->test_mode()) {
          break;
        }
      }
      if (eviction_policy::over_work_budget(
              empty, deleted_entries,
              !empty && deleted_entries <= 20
                  ? (TimeTicks::Now() - start).InMilliseconds()
                  : 0)) {
        base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
            FROM_HERE, base::BindOnce(&Eviction::TrimCache,
                                      ptr_factory_.GetWeakPtr(), false));
        break;
      }
    }
    if (!empty)
      list = kListsToSearch;
  }

  if (empty) {
    TrimDeleted(true);
  } else if (ShouldTrimDeleted()) {
    base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE, base::BindOnce(&Eviction::TrimDeleted,
                                  ptr_factory_.GetWeakPtr(), empty));
  }

  trim_->policy->set_trimming(false);
  return;
}

void Eviction::UpdateRankV2(EntryImpl* entry) {
  rankings_->UpdateRank(entry->rankings(), GetListForEntryV2(entry));
}

void Eviction::OnOpenEntryV2(EntryImpl* entry) {
  EntryStore* info = entry->entry()->Data();
  DCHECK_EQ(ENTRY_NORMAL, info->state);

  const auto update = eviction_policy::opened(info->reuse_count);
  if (!update.modified) {
    return;
  }
  info->reuse_count = update.count;
  entry->entry()->set_modified();
  if (update.old_list >= 0) {
    rankings_->Remove(entry->rankings(),
                      static_cast<Rankings::List>(update.old_list), true);
    rankings_->Insert(entry->rankings(),
                      static_cast<Rankings::List>(update.new_list));
    entry->entry()->Store();
  }
}

void Eviction::OnCreateEntryV2(EntryImpl* entry) {
  EntryStore* info = entry->entry()->Data();
  switch (info->state) {
    case ENTRY_NORMAL: {
      DCHECK(!info->reuse_count);
      DCHECK(!info->refetch_count);
      break;
    };
    case ENTRY_EVICTED: {
      const auto counts =
          eviction_policy::refetched(info->reuse_count, info->refetch_count);
      info->reuse_count = counts.reuse;
      info->refetch_count = counts.refetch;
      info->state = ENTRY_NORMAL;
      entry->entry()->Store();
      rankings_->Remove(entry->rankings(), Rankings::DELETED, true);
      break;
    };
    default:
      DUMP_WILL_BE_NOTREACHED();
  }

  rankings_->Insert(entry->rankings(), GetListForEntryV2(entry));
}

void Eviction::OnDoomEntryV2(EntryImpl* entry) {
  EntryStore* info = entry->entry()->Data();
  if (ENTRY_NORMAL != info->state)
    return;

  if (entry->LeaveRankingsBehind()) {
    info->state = ENTRY_DOOMED;
    entry->entry()->Store();
    return;
  }

  rankings_->Remove(entry->rankings(), GetListForEntryV2(entry), true);

  info->state = ENTRY_DOOMED;
  entry->entry()->Store();
  rankings_->Insert(entry->rankings(), Rankings::DELETED);
}

void Eviction::OnDestroyEntryV2(EntryImpl* entry) {
  if (entry->LeaveRankingsBehind())
    return;

  rankings_->Remove(entry->rankings(), Rankings::DELETED, true);
}

Rankings::List Eviction::GetListForEntryV2(EntryImpl* entry) {
  EntryStore* info = entry->entry()->Data();
  DCHECK_EQ(ENTRY_NORMAL, info->state);

  static_assert(Rankings::NO_USE == 0 && Rankings::LOW_USE == 1 &&
                Rankings::HIGH_USE == 2);
  return static_cast<Rankings::List>(eviction_policy::rank(info->reuse_count));
}

// This is a minimal implementation that just discards the oldest nodes.
// TODO(rvargas): Do something better here.
void Eviction::TrimDeleted(bool empty) {
  TRACE_EVENT0("disk_cache", "Eviction::TrimDeleted");

  if (backend_->disabled_)
    return;

  static constexpr int kMaxDeletedPerCall = 20;
  TimeTicks start = TimeTicks::Now();
  Rankings::ScopedRankingsBlock node(rankings_);
  Rankings::ScopedRankingsBlock next(
    rankings_, rankings_->GetPrev(node.get(), Rankings::DELETED));
  int deleted_entries = 0;
  while (next.get() && eviction_policy::wants_deleted_node(
                           empty, deleted_entries,
                           !empty && deleted_entries < kMaxDeletedPerCall
                               ? (TimeTicks::Now() - start).InMilliseconds()
                               : 0)) {
    node.reset(next.release());
    next.reset(rankings_->GetPrev(node.get(), Rankings::DELETED));
    if (RemoveDeletedNode(node.get()))
      deleted_entries++;
    if (trim_->policy->test_mode()) {
      break;
    }
  }

  if (!empty && new_eviction_) {
    // TODO(crbug.com/433551601): Remove this histogram once issue 433551601 is
    // resolved.
    base::UmaHistogramExactLinear("DiskCache.0.TrimmedDeletedRankingEntries",
                                  deleted_entries, kMaxDeletedPerCall + 1);
  }

  if (deleted_entries && !empty && ShouldTrimDeleted()) {
    base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE, base::BindOnce(&Eviction::TrimDeleted,
                                  ptr_factory_.GetWeakPtr(), false));
  }

  return;
}

bool Eviction::RemoveDeletedNode(CacheRankingsBlock* node) {
  scoped_refptr<EntryImpl> entry =
      backend_->GetEnumeratedEntry(node, Rankings::DELETED);
  if (!entry)
    return false;

  bool doomed = (entry->entry()->Data()->state == ENTRY_DOOMED);
  entry->entry()->Data()->state = ENTRY_DOOMED;
  entry->DoomImpl();
  return !doomed;
}

bool Eviction::NodeIsOldEnough(CacheRankingsBlock* node, int list) {
  if (!node)
    return false;

  const Time used = Time::FromInternalValue(node->Data()->last_used);
  return eviction_policy::old_enough((Time::Now() - used).InHours(), list);
}

int Eviction::SelectListByLength(
    std::array<Rankings::ScopedRankingsBlock, kListsToSearch>& next) {
  const int entries = header_->num_entries;
  const int deleted = header_->lru.sizes[Rankings::DELETED];
  const int no_use = header_->lru.sizes[Rankings::NO_USE];
  const int low_use = header_->lru.sizes[Rankings::LOW_USE];
  const int candidate = eviction_policy::select_by_length(
      entries, deleted, no_use, low_use, /*old_low=*/true, /*old_high=*/true);
  if (candidate == Rankings::NO_USE) {
    return candidate;
  }
  const bool old = NodeIsOldEnough(next[candidate].get(), 0);
  return eviction_policy::select_by_length(entries, deleted, no_use, low_use,
                                           old, old);
}

}  // namespace disk_cache
