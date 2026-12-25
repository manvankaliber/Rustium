// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/reporting/reporting_garbage_collector.h"

#include <utility>
#include <vector>

#include "base/containers/flat_set.h"
#include "base/functional/bind.h"
#include "base/memory/raw_ptr.h"
#include "base/time/tick_clock.h"
#include "base/time/time.h"
#include "base/timer/timer.h"
#include "net/reporting/reporting_cache.h"
#include "net/reporting/reporting_cache_impl.rs.h"
#include "net/reporting/reporting_cache_observer.h"
#include "net/reporting/reporting_context.h"
#include "net/reporting/reporting_policy.h"
#include "net/reporting/reporting_report.h"

namespace net {

namespace {

class ReportingGarbageCollectorImpl : public ReportingGarbageCollector,
                                      public ReportingCacheObserver {
 public:
  explicit ReportingGarbageCollectorImpl(ReportingContext* context)
      : context_(context), timer_(std::make_unique<base::OneShotTimer>()) {
    context_->AddCacheObserver(this);
  }

  // ReportingGarbageCollector implementation:

  ~ReportingGarbageCollectorImpl() override {
    context_->RemoveCacheObserver(this);
  }

  void SetTimerForTesting(std::unique_ptr<base::OneShotTimer> timer) override {
    timer_ = std::move(timer);
  }

  // ReportingObserver implementation:
  void OnReportsUpdated() override { EnsureTimerIsRunning(); }
  void OnEndpointsUpdatedForOrigin(
      const std::vector<ReportingEndpoint>& endpoints) override {
    EnsureTimerIsRunning();
  }

 private:
  // TODO(crbug.com/41430426): Garbage collect clients, reports with no matching
  // endpoints.
  void CollectGarbage() {
    base::TimeTicks now = context_->tick_clock().NowTicks();
    const ReportingPolicy& policy = context_->policy();

    const base::flat_set<base::UnguessableToken> expired_sources =
        context_->cache()->GetExpiredSources();

    std::vector<raw_ptr<const ReportingReport, VectorExperimental>> all_reports;
    context_->cache()->GetReports(&all_reports);

    std::vector<reporting_cache_impl::GarbageReport> reports;
    reports.reserve(all_reports.size());
    for (const ReportingReport* report : all_reports) {
      size_t source = expired_sources.size();
      if (report->reporting_source) {
        auto it = expired_sources.find(*report->reporting_source);
        if (it != expired_sources.end()) {
          source = it - expired_sources.begin();
        }
      }
      reports.push_back(
          {report->attempts, (now - report->queued).InMicroseconds(), source});
    }

    const auto plan = reporting_cache_impl::plan_garbage_collection(
        rust::Slice<const reporting_cache_impl::GarbageReport>(reports.data(),
                                                               reports.size()),
        expired_sources.size(), policy.max_report_attempts,
        policy.max_report_age.InMicroseconds());
    auto reports_at = [&all_reports](const rust::Vec<size_t>& indices) {
      std::vector<raw_ptr<const ReportingReport, VectorExperimental>> selected;
      selected.reserve(indices.size());
      for (size_t index : indices) {
        selected.push_back(all_reports[index]);
      }
      return selected;
    };
    const auto failed_reports = reports_at(plan.failed);
    const auto expired_reports = reports_at(plan.expired);

    // Don't restart the timer on the garbage collector's own updates.
    context_->RemoveCacheObserver(this);
    context_->cache()->RemoveReports(failed_reports);
    context_->cache()->RemoveReports(expired_reports);
    for (size_t source : plan.sources) {
      context_->cache()->RemoveSourceAndEndpoints(
          *(expired_sources.begin() + source));
    }
    context_->AddCacheObserver(this);
  }

  void EnsureTimerIsRunning() {
    if (timer_->IsRunning()) {
      return;
    }

    timer_->Start(FROM_HERE, context_->policy().garbage_collection_interval,
                  base::BindOnce(&ReportingGarbageCollectorImpl::CollectGarbage,
                                 base::Unretained(this)));
  }

  raw_ptr<ReportingContext> context_;
  std::unique_ptr<base::OneShotTimer> timer_;
};

}  // namespace

// static
std::unique_ptr<ReportingGarbageCollector> ReportingGarbageCollector::Create(
    ReportingContext* context) {
  return std::make_unique<ReportingGarbageCollectorImpl>(context);
}

ReportingGarbageCollector::~ReportingGarbageCollector() = default;

}  // namespace net
