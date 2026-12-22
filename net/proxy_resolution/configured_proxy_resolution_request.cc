// Copyright 2020 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/proxy_resolution/configured_proxy_resolution_request.h"

#include <optional>
#include <utility>

#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "net/base/net_errors.h"
#include "net/log/net_log_event_type.h"
#include "net/log/net_log_source_type.h"
#include "net/proxy_resolution/configured_proxy_policy.rs.h"
#include "net/proxy_resolution/configured_proxy_resolution_service.h"
#include "net/proxy_resolution/proxy_info.h"
#include "third_party/abseil-cpp/absl/container/flat_hash_set.h"

namespace net {

namespace {

bool ExpectsEmptyAddressList(
    const ProxyConfig::ProxyOverrideRule::DnsProbeCondition& condition) {
  return condition.result ==
         ProxyConfig::ProxyOverrideRule::DnsProbeCondition::Result::kNotFound;
}

base::DictValue CreateEndHostResolutionNetLogParams(
    const url::SchemeHostPort& host,
    const ResolveHostResult& result,
    bool was_resolved_sync) {
  base::DictValue dict;
  dict.Set("host", host.Serialize());
  dict.Set("was_resolved_sync", was_resolved_sync);
  result.AddToDict(dict);
  return dict;
}

}  // namespace

ConfiguredProxyResolutionRequest::ConfiguredProxyResolutionRequest(
    ConfiguredProxyResolutionService* service,
    const GURL& url,
    const std::string& method,
    const NetworkAnonymizationKey& network_anonymization_key,
    handles::NetworkHandle target_network,
    ProxyInfo* results,
    CompletionOnceCallback user_callback,
    const NetLogWithSource& net_log,
    RequestPriority priority)
    : service_(service),
      user_callback_(std::move(user_callback)),
      results_(results),
      url_(url),
      method_(method),
      network_anonymization_key_(network_anonymization_key),
      target_network_(target_network),
      net_log_(net_log),
      priority_(priority),
      creation_time_(base::TimeTicks::Now()) {
  CHECK(!user_callback_.is_null());
}

ConfiguredProxyResolutionRequest::~ConfiguredProxyResolutionRequest() {
  if (service_) {
    service_->RemovePendingRequest(this);
    CancelActiveJob();

    // This should be emitted last, after any message `CancelActiveJob()` may
    // trigger.
    net_log_.EndEvent(NetLogEventType::PROXY_RESOLUTION_SERVICE);
  }
}

// Starts the resolve proxy request.
int ConfiguredProxyResolutionRequest::Start() {
  CHECK(!was_completed());
  CHECK(!is_started());

  CHECK(service_->config_);
  traffic_annotation_ = MutableNetworkTrafficAnnotationTag(
      service_->config_->traffic_annotation());

  if (!service_->config_->value().proxy_override_rules().empty()) {
    net_log_.BeginEvent(NetLogEventType::PROXY_RESOLUTION_OVERRIDE_RULES);

    using configured_proxy_policy::DnsProgress;
    for (const auto& rule : service_->config_->value().proxy_override_rules()) {
      if (!rule.MatchesDestination(url_)) {
        continue;
      }

      // A synchronous mismatch skips the remaining probes for this rule. An
      // asynchronous probe leaves the rule eligible until its result arrives.
      bool eligible = true;
      for (const auto& condition : rule.dns_conditions) {
        // A host can appear in more than one rule, so completion may arrive
        // more than once for the same host.
        auto result = service_->RequestHostResolution(
            condition, weak_factory_.GetWeakPtr(), network_anonymization_key_,
            target_network_, net_log_, priority_);
        if (!result) {
          continue;
        }

        net_log_.AddEvent(
            NetLogEventType::PROXY_OVERRIDE_END_HOST_RESOLUTION, [&] {
              return CreateEndHostResolutionNetLogParams(
                  condition.host, *result, /*was_resolved_sync=*/true);
            });
        if (configured_proxy_policy::observe_dns(
                DnsProgress::Satisfied, /*available=*/true,
                ExpectsEmptyAddressList(condition),
                result->is_address_list_empty) == DnsProgress::Failed) {
          eligible = false;
          break;
        }
        dns_results_.emplace(condition.host, *result);
      }
      if (eligible) {
        applicable_override_rules_.push(rule);
      }
    }

    if (applicable_override_rules_.empty()) {
      // No override rules applied.
      net_log_.EndEvent(NetLogEventType::PROXY_RESOLUTION_OVERRIDE_RULES);
    }
  }

  return ContinueProxyResolution();
}

void ConfiguredProxyResolutionRequest::ResumeOrCompleteSynchronously() {
  int rv;
  if (override_rules_evaluated_) {
    rv = ContinueProxyResolution();
  } else {
    rv = service_->TryResolveSynchronously(
        url_, /*bypass_override_rules=*/false, net_log_, results_);
    if (rv == ERR_IO_PENDING) {
      rv = Start();
    }
  }

  if (rv != ERR_IO_PENDING) {
    OnAsyncResolutionComplete(rv);
  }
}

void ConfiguredProxyResolutionRequest::CancelActiveJob() {
  net_log_.AddEvent(NetLogEventType::CANCELLED);

  if (!applicable_override_rules_.empty()) {
    net_log_.EndEvent(NetLogEventType::PROXY_RESOLUTION_OVERRIDE_RULES);
  }

  ResetActiveJobState();
  CHECK(!is_started());
}

bool ConfiguredProxyResolutionRequest::CancelResolveJob() {
  if (!resolve_job_) {
    return false;
  }

  net_log_.AddEvent(NetLogEventType::CANCELLED);
  resolve_job_.reset();
  override_rules_evaluated_ = true;
  CHECK(!is_started());
  return true;
}

int ConfiguredProxyResolutionRequest::FinalizeRequestResult(int result_code) {
  CHECK(!was_completed());

  // Clear state so that `is_started()` returns false while
  // ProcessResolutionResult() runs.
  if (is_started()) {
    ResetActiveJobState();
  }

  // Detach `service_` and `results_` before `ProcessResolutionResult()` in case
  // a sibling callback synchronously destroys `this` or `results` (avoids
  // double-removal in our destructor and dangling raw_ptrs).
  ConfiguredProxyResolutionService* service = std::exchange(service_, nullptr);
  ProxyInfo* results = std::exchange(results_, nullptr);
  base::WeakPtr<ConfiguredProxyResolutionRequest> weak_this =
      weak_factory_.GetWeakPtr();

  // Note that ProcessResolutionResult might modify `results`.
  int rv =
      service->ProcessResolutionResult(url_, network_anonymization_key_,
                                       method_, results, result_code, net_log_);
  if (!weak_this) {
    return ERR_ABORTED;
  }

  // Make a note in the results which configuration was in use at the
  // time of the resolve.
  results->set_proxy_resolve_start_time(creation_time_);
  results->set_proxy_resolve_end_time(base::TimeTicks::Now());

  // If annotation is not already set, e.g. through TryResolveSynchronously
  // function, use in-progress-resolve annotation.
  if (!results->traffic_annotation().is_valid()) {
    results->set_traffic_annotation(traffic_annotation_);
  }

  // If proxy is set without error, ensure that an annotation is provided.
  if (result_code != ERR_ABORTED && !rv) {
    // TODO(crbug.com/469006851): Turn this back into a CHECK once crashes were
    // fully fixed.
    DCHECK(results->traffic_annotation().is_valid());
  }

  // Reset the state associated with in-progress-resolve.
  traffic_annotation_.reset();

  return rv;
}

void ConfiguredProxyResolutionRequest::BeginWaitEvent(
    NetLogEventType event_type) {
  if (current_wait_event_ == event_type) {
    return;
  }
  EndWaitEvent();
  current_wait_event_ = event_type;
  net_log_.BeginEvent(event_type);
}

void ConfiguredProxyResolutionRequest::EndWaitEvent() {
  if (!current_wait_event_) {
    return;
  }
  net_log_.EndEvent(*current_wait_event_);
  current_wait_event_.reset();
}

LoadState ConfiguredProxyResolutionRequest::GetLoadState() const {
  LoadState load_state = LOAD_STATE_IDLE;
  if (service_ && service_->GetLoadStateIfAvailable(&load_state)) {
    return load_state;
  }

  if (is_started()) {
    return resolve_job_->GetLoadState();
  }
  return LOAD_STATE_RESOLVING_PROXY_FOR_URL;
}

void ConfiguredProxyResolutionRequest::OnAsyncResolutionComplete(
    int result_code) {
  CHECK(!was_completed());

  // Remove `this` from the service before notifying it of completion to
  // prevent re-entrant dispatch if the service re-initializes synchronously.
  service_->RemovePendingRequest(this);

  base::WeakPtr<ConfiguredProxyResolutionRequest> weak_this =
      weak_factory_.GetWeakPtr();
  result_code = FinalizeRequestResult(result_code);
  if (!weak_this) {
    return;
  }

  CompletionOnceCallback callback = std::move(user_callback_);
  user_callback_.Reset();
  std::move(callback).Run(result_code);
}

int ConfiguredProxyResolutionRequest::ContinueProxyResolution() {
  int rv = OK;
  bool selected_proxy = false;
  if (!applicable_override_rules_.empty()) {
    rv = EvaluateApplicableOverrideRules();
    selected_proxy = rv != ERR_IO_PENDING && !results_->is_empty();
  }
  const bool pending = rv == ERR_IO_PENDING;
  const bool ready = !pending && !selected_proxy && service_->IsReady();
  using configured_proxy_policy::RequestAction;
  switch (configured_proxy_policy::after_override_rules(pending, selected_proxy,
                                                        ready)) {
    case RequestAction::Return:
      return rv;
    case RequestAction::WaitForRoutes:
      // A dynamic update can start while override-rule probes are in flight.
      CHECK(service_->IsPacReady());
      BeginWaitEvent(
          NetLogEventType::
              PROXY_RESOLUTION_SERVICE_WAITING_FOR_DYNAMIC_PROXY_CONFIGS);
      return ERR_IO_PENDING;
    case RequestAction::TrySynchronous:
      break;
  }

  rv = service_->TryResolveSynchronously(url_, /*bypass_override_rules=*/true,
                                         net_log_, results_);
  if (rv != ERR_IO_PENDING) {
    return rv;
  }
  if (service_->ApplyPacBypassRules(url_, results_)) {
    return OK;
  }

  return service_->GetProxyResolver()->GetProxyForURL(
      url_, network_anonymization_key_, results_,
      base::BindOnce(
          &ConfiguredProxyResolutionRequest::OnAsyncResolutionComplete,
          base::Unretained(this)),
      &resolve_job_, net_log_);
}

void ConfiguredProxyResolutionRequest::OnDnsHostResolved(
    const url::SchemeHostPort& host,
    const ResolveHostResult& result) {
  if (applicable_override_rules_.empty()) {
    // DNS resolution is only required for override rules. Ignore these function
    // calls if the current request is not resolving override rules.
    return;
  }

  // Using `try_emplace` as this line may be hit multiple times for the same
  // host (see comment in `Start`).
  auto [unused, inserted] = dns_results_.try_emplace(host, result);
  // Entry already existed, likely with the same value as before. Same value or
  // not, we keep the old result, so there's nothing else to do.
  if (!inserted) {
    return;
  }

  net_log_.AddEvent(NetLogEventType::PROXY_OVERRIDE_END_HOST_RESOLUTION, [&] {
    return CreateEndHostResolutionNetLogParams(host, result,
                                               /*was_resolved_sync=*/false);
  });

  if (!service_) {
    return;
  }

  int rv = ContinueProxyResolution();
  if (rv == ERR_IO_PENDING) {
    // Missing a required DNS resolution, or waiting on service readiness / PAC.
    return;
  }

  OnAsyncResolutionComplete(rv);
}

int ConfiguredProxyResolutionRequest::EvaluateApplicableOverrideRules() {
  while (!applicable_override_rules_.empty()) {
    const auto& applicable_rule = applicable_override_rules_.front();

    using configured_proxy_policy::DnsProgress;
    auto progress = DnsProgress::Satisfied;
    for (const auto& condition : applicable_rule.dns_conditions) {
      const auto result = dns_results_.find(condition.host);
      const bool available = result != dns_results_.end();
      progress = configured_proxy_policy::observe_dns(
          progress, available, ExpectsEmptyAddressList(condition),
          available && result->second.is_address_list_empty);
      if (progress == DnsProgress::Pending) {
        return ERR_IO_PENDING;
      }
    }

    if (progress == DnsProgress::Satisfied) {
      net_log_.AddEvent(NetLogEventType::PROXY_RESOLUTION_OVERRIDE_RULE_APPLIED,
                        [&] { return applicable_rule.ToDict(); });
      results_->UseProxyList(applicable_rule.proxy_list);
      break;
    }

    // Conditions were evaluated successfully, but are not satisfied. This
    // current rule is therefore no longer applicable.
    applicable_override_rules_.pop();
  }

  override_rules_evaluated_ = results_->is_empty();
  dns_results_.clear();
  net_log_.EndEvent(NetLogEventType::PROXY_RESOLUTION_OVERRIDE_RULES);
  return OK;
}

void ConfiguredProxyResolutionRequest::ResetActiveJobState() {
  // The request may already be running in the resolver.
  resolve_job_.reset();
  applicable_override_rules_ = base::queue<ProxyConfig::ProxyOverrideRule>();
  override_rules_evaluated_ = false;
  dns_results_.clear();
}

}  // namespace net
