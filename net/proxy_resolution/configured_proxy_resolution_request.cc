// Copyright 2020 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/proxy_resolution/configured_proxy_resolution_request.h"

#include <optional>
#include <utility>

#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "net/base/net_errors.h"
#include "net/log/net_log_event_type.h"
#include "net/log/net_log_source_type.h"
#include "net/proxy_resolution/configured_proxy_resolution_service.h"
#include "net/proxy_resolution/proxy_info.h"
#include "net/proxy_resolution/proxy_override_request.rs.h"

namespace net {

namespace {

proxy_override::Host ProbeHost(const url::SchemeHostPort& host) {
  return {base::SpanToRustSlice(base::as_byte_span(host.scheme())),
          base::SpanToRustSlice(base::as_byte_span(host.host())), host.port()};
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
      creation_time_(base::TimeTicks::Now()),
      overrides_(proxy_override::new_request()) {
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

bool ConfiguredProxyResolutionRequest::is_started() const {
  return resolve_job_ || overrides_->evaluating();
}

void ConfiguredProxyResolutionRequest::ResetOverrideRulesEvaluated() {
  DCHECK(!is_started());
  overrides_->reset();
  rule_payloads_.clear();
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

    for (const auto& rule : service_->config_->value().proxy_override_rules()) {
      if (rule.MatchesDestination(url_)) {
        overrides_->begin_rule(rule_payloads_.size());
        bool keep = true;
        for (const auto& dns_condition : rule.dns_conditions) {
          // DNS resolution requests are keyed by the host and the network
          // anonymization key, but not by listeners. This means that a given
          // request may end up as listener multiple times for the same DNS host
          // resolution requests (e.g. if the same host is in multiple rules).
          // This is fine, as long as `OnDnsHostResolved` knows how to handle
          // multiple calls for the same host.
          auto result = service_->RequestHostResolution(
              dns_condition, weak_factory_.GetWeakPtr(),
              network_anonymization_key_, target_network_, net_log_, priority_);
          if (result) {
            net_log_.AddEvent(
                NetLogEventType::PROXY_OVERRIDE_END_HOST_RESOLUTION, [&] {
                  return CreateEndHostResolutionNetLogParams(
                      dns_condition.host, result.value(),
                      /*was_resolved_sync=*/true);
                });
          }
          using Condition = ProxyConfig::ProxyOverrideRule::DnsProbeCondition;
          keep = overrides_->add_condition(
              ProbeHost(dns_condition.host),
              dns_condition.result == Condition::Result::kResolved,
              result.has_value(), result && !result->is_address_list_empty);
          if (!keep) {
            break;
          }
        }
        if (keep) {
          rule_payloads_.push_back(rule);
        }
      }
    }

    if (!overrides_->evaluating()) {
      // No override rules applied.
      net_log_.EndEvent(NetLogEventType::PROXY_RESOLUTION_OVERRIDE_RULES);
    }
  }

  return ContinueProxyResolution();
}

void ConfiguredProxyResolutionRequest::ResumeOrCompleteSynchronously() {
  int rv;
  if (overrides_->bypass_on_resume()) {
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

  if (overrides_->evaluating()) {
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
  overrides_->cancel_resolver();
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
  if (service_ && service_->GetLoadStateIfAvailable(&load_state))
    return load_state;

  // DNS probes start a request before there is a PAC job to query.
  if (resolve_job_) {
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
  if (overrides_->evaluating()) {
    int rv = EvaluateApplicableOverrideRules();
    if (rv == ERR_IO_PENDING || !results_->is_empty()) {
      return rv;
    }
  }

  if (!service_->IsReady()) {
    // A dynamic routing config update started while override rule DNS probes
    // were in flight. Pause here (with `is_started() == false`) so the service
    // resumes this request once ready.
    CHECK(service_->IsPacReady());
    BeginWaitEvent(
        NetLogEventType::
            PROXY_RESOLUTION_SERVICE_WAITING_FOR_DYNAMIC_PROXY_CONFIGS);
    return ERR_IO_PENDING;
  }

  // Required in case some override rules needed to run asynchronously, but
  // ended up not applying, and there are e.g. dynamic routing rules or manual
  // proxy settings as fallback.
  int rv = service_->TryResolveSynchronously(
      url_, /*bypass_override_rules=*/true, net_log_, results_);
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
  if (!overrides_->receive(ProbeHost(host), !result.is_address_list_empty)) {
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
  const auto selection = overrides_->select();
  switch (selection.action) {
    case proxy_override::Action::Pending:
      return ERR_IO_PENDING;
    case proxy_override::Action::Apply: {
      CHECK_LT(selection.index, rule_payloads_.size());
      const auto& rule = rule_payloads_[selection.index];
      net_log_.AddEvent(NetLogEventType::PROXY_RESOLUTION_OVERRIDE_RULE_APPLIED,
                        [&] { return rule.ToDict(); });
      results_->UseProxyList(rule.proxy_list);
      break;
    }
    case proxy_override::Action::Fallback:
      break;
  }
  overrides_->finish_probes(results_->is_empty());
  net_log_.EndEvent(NetLogEventType::PROXY_RESOLUTION_OVERRIDE_RULES);
  return OK;
}

void ConfiguredProxyResolutionRequest::ResetActiveJobState() {
  // The request may already be running in the resolver.
  resolve_job_.reset();
  overrides_->reset();
  rule_payloads_.clear();
}

}  // namespace net
