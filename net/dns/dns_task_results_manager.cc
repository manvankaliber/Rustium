// Copyright 2024 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/dns_task_results_manager.h"

#include <algorithm>
#include <iterator>
#include <map>
#include <memory>
#include <string>
#include <string_view>
#include <utility>
#include <variant>
#include <vector>

#include "base/containers/flat_set.h"
#include "base/containers/span_rust.h"
#include "base/memory/raw_ptr.h"
#include "base/metrics/field_trial_params.h"
#include "base/metrics/histogram_functions.h"
#include "base/strings/string_number_conversions.h"
#include "base/time/time.h"
#include "base/timer/timer.h"
#include "net/base/connection_endpoint_metadata.h"
#include "net/base/features.h"
#include "net/base/ip_address.h"
#include "net/base/ip_endpoint.h"
#include "net/base/net_errors.h"
#include "net/dns/dns_alias_utility.h"
#include "net/dns/dns_network_endpoints.rs.h"
#include "net/dns/host_resolver.h"
#include "net/dns/host_resolver_dns_task.h"
#include "net/dns/host_resolver_internal_result.h"
#include "net/dns/https_record_rdata.h"
#include "net/dns/public/dns_query_type.h"
#include "net/dns/public/host_resolver_results.h"
#include "net/log/net_log_event_type.h"
#include "net/log/net_log_with_source.h"
#include "url/scheme_host_port.h"

namespace net {

namespace {

dns_service_endpoints::Query AsQuery(DnsQueryType query) {
  switch (query) {
    case DnsQueryType::A:
      return dns_service_endpoints::Query::A;
    case DnsQueryType::AAAA:
      return dns_service_endpoints::Query::Aaaa;
    case DnsQueryType::HTTPS:
      return dns_service_endpoints::Query::Https;
    default:
      return dns_service_endpoints::Query::Other;
  }
}

// https://datatracker.ietf.org/doc/html/draft-pauly-v6ops-happy-eyeballs-v3-02#name-summary-of-configurable-val
constexpr base::FeatureParam<base::TimeDelta> kResolutionDelay{
    &features::kHappyEyeballsV3,
    "resolution_delay",
    base::Milliseconds(50),
};

}  // namespace

// static
base::TimeDelta DnsTaskResultsManager::GetResolutionDelay() {
  return kResolutionDelay.Get();
}

DnsTaskResultsManager::DnsTaskResultsManager(Delegate* delegate,
                                             HostResolver::Host host,
                                             DnsQueryTypeSet query_types,
                                             const NetLogWithSource& net_log)
    : delegate_(delegate),
      host_(std::move(host)),
      query_types_(query_types),
      net_log_(net_log),
      results_(dns_service_endpoints::new_results(
          query_types.Has(DnsQueryType::A),
          query_types.Has(DnsQueryType::AAAA),
          query_types.Has(DnsQueryType::HTTPS))) {
  CHECK(delegate_);
}

DnsTaskResultsManager::~DnsTaskResultsManager() = default;

void DnsTaskResultsManager::ProcessDnsTransactionResults(
    DnsQueryType query_type,
    HostResolverDnsTask::ResultRefs results) {
  CHECK(query_types_.Has(query_type));

  const bool stop_on_aaaa =
      query_type == DnsQueryType::AAAA && resolution_delay_timer_.IsRunning();
  results_->begin(AsQuery(query_type), stop_on_aaaa);
  if (stop_on_aaaa) {
    MaybeStopResolutionDelayTimer();
  }

  std::vector<std::string_view> new_aliases;

  for (const auto& result : results) {
    if (!aliases_.contains(result->domain_name())) {
      new_aliases.emplace_back(result->domain_name());
    }

    switch (result->type()) {
      case HostResolverInternalResult::Type::kData: {
        for (const auto& endpoint : result->AsData().endpoints()) {
          CHECK_EQ(endpoint.port(), 0);
          results_->address(
              base::SpanToRustSlice(base::as_byte_span(result->domain_name())),
              base::SpanToRustSlice(endpoint.address().bytes().span()),
              /*hint=*/false);
        }
        break;
      }
      case HostResolverInternalResult::Type::kMetadata: {
        CHECK_EQ(query_type, DnsQueryType::HTTPS);
        RecordAddressHintsMetrics(result->AsMetadata().address_hints(),
                                  /*is_terminal_transaction=*/false);
        for (const auto& [priority, metadata] :
             result->AsMetadata().metadatas()) {
          metadata_.push_back(metadata);
          results_->metadata(
              base::SpanToRustSlice(base::as_byte_span(metadata.target_name)),
              priority, metadata_.size(),
              metadata != ConnectionEndpointMetadata());
        }
        for (const auto& [target, hints] :
             result->AsMetadata().address_hints()) {
          const auto domain = base::SpanToRustSlice(base::as_byte_span(target));
          if (Ipv4HintsUsable()) {
            for (const auto& address : hints.ipv4_hints) {
              CHECK(address.IsIPv4());
              results_->address(domain,
                                base::SpanToRustSlice(address.bytes().span()),
                                /*hint=*/true);
            }
          }
          if (Ipv6HintsUsable()) {
            for (const auto& address : hints.ipv6_hints) {
              CHECK(address.IsIPv6());
              results_->address(domain,
                                base::SpanToRustSlice(address.bytes().span()),
                                /*hint=*/true);
            }
          }
        }
        break;
      }
      case net::HostResolverInternalResult::Type::kAlias: {
        if (!aliases_.contains(result->AsAlias().alias_target())) {
          new_aliases.emplace_back(result->AsAlias().alias_target());
        }

        break;
      }
      case net::HostResolverInternalResult::Type::kError:
        if (result->AsError().error() == ERR_NAME_NOT_RESOLVED) {
          results_->name_not_resolved();
        }
        break;
    }
  }

  // Only fix up and insert aliases if new ones were added.
  if (!new_aliases.empty()) {
    base::flat_set<std::string> fixed_up_aliases =
        dns_alias_utility::FixUpDnsAliases(
            base::flat_set<std::string_view>(std::move(new_aliases)));
    if (aliases_.empty()) {
      aliases_ = std::move(fixed_up_aliases);
    } else if (!fixed_up_aliases.empty()) {
      std::vector<std::string> extracted_aliases =
          std::move(fixed_up_aliases).extract();
      aliases_.insert(std::make_move_iterator(extracted_aliases.begin()),
                      std::make_move_iterator(extracted_aliases.end()));
    }
  }

  const auto plan = results_->finish(resolution_delay_timer_.IsRunning(),
                                     !current_endpoints_.empty());
  if (plan.start_timer) {
    resolution_delay_start_time_ = base::TimeTicks::Now();
    net_log_.BeginEvent(
        NetLogEventType::HOST_RESOLVER_SERVICE_ENDPOINTS_RESOLUTION_DELAY);
    resolution_delay_timer_.Start(
        FROM_HERE, GetResolutionDelay(),
        base::BindOnce(&DnsTaskResultsManager::OnAaaaResolutionTimedout,
                       base::Unretained(this)));
  }
  if (plan.stop_timer) {
    MaybeStopResolutionDelayTimer();
  }
  switch (plan.publish) {
    case dns_service_endpoints::Publish::None:
      return;
    case dns_service_endpoints::Publish::Notify:
      delegate_->OnServiceEndpointsUpdated();
      return;
    case dns_service_endpoints::Publish::Update:
      UpdateEndpoints();
      return;
  }
}

const std::vector<ServiceEndpoint>& DnsTaskResultsManager::GetCurrentEndpoints()
    const {
  return current_endpoints_;
}

const base::flat_set<std::string>& DnsTaskResultsManager::GetAliases() const {
  return aliases_;
}

bool DnsTaskResultsManager::IsMetadataReady() const {
  return results_->metadata_ready();
}

void DnsTaskResultsManager::OnAaaaResolutionTimedout() {
  results_->timeout();
  RecordResolutionDelayResult(/*timedout=*/true);
  UpdateEndpoints();
}

void DnsTaskResultsManager::UpdateEndpoints() {
  const auto endpoints = results_->endpoints();
  const bool had_endpoints = !current_endpoints_.empty();
  current_endpoints_.clear();
  current_endpoints_.reserve(endpoints.size());
  for (const auto& entry : endpoints) {
    ServiceEndpoint endpoint;
    for (const auto& address : entry.ipv4) {
      endpoint.ipv4_endpoints.emplace_back(IPAddress(address.bytes),
                                           host_.GetPort());
    }
    for (const auto& address : entry.ipv6) {
      endpoint.ipv6_endpoints.emplace_back(IPAddress(address.bytes),
                                           host_.GetPort());
    }
    if (entry.metadata != 0) {
      endpoint.metadata = metadata_.at(entry.metadata - 1);
    }
    current_endpoints_.push_back(std::move(endpoint));
  }

  if (current_endpoints_.empty() && !had_endpoints) {
    return;
  }

  net_log_.AddEvent(NetLogEventType::HOST_RESOLVER_SERVICE_ENDPOINTS_UPDATED,
                    [&] {
                      base::DictValue dict;
                      base::ListValue netlog_endpoints;
                      for (size_t i = 0; i < current_endpoints_.size(); ++i) {
                        base::DictValue value = current_endpoints_[i].ToValue();
                        if (endpoints[i].ipv4_from_hints) {
                          value.Set("ipv4_endpoints_from_hints", true);
                        }
                        if (endpoints[i].ipv6_from_hints) {
                          value.Set("ipv6_endpoints_from_hints", true);
                        }
                        netlog_endpoints.Append(std::move(value));
                      }
                      dict.Set("endpoints", std::move(netlog_endpoints));
                      return dict;
                    });

  delegate_->OnServiceEndpointsUpdated();
}

bool DnsTaskResultsManager::MaybeStopResolutionDelayTimer() {
  if (resolution_delay_timer_.IsRunning()) {
    resolution_delay_timer_.Stop();
    RecordResolutionDelayResult(/*timedout=*/false);
    return true;
  }
  return false;
}

bool DnsTaskResultsManager::Ipv4HintsUsable() const {
  return results_->ipv4_hints_usable();
}

bool DnsTaskResultsManager::Ipv6HintsUsable() const {
  return results_->ipv6_hints_usable();
}

void DnsTaskResultsManager::RecordAddressHintsMetrics(
    const HostResolverInternalMetadataResult::AddressHintsMap& address_hints,
    bool is_terminal_transaction) {
  bool has_ipv4_hints = false;
  bool has_ipv6_hints = false;
  for (const auto& [target_name, hints] : address_hints) {
    has_ipv4_hints |= !hints.ipv4_hints.empty();
    has_ipv6_hints |= !hints.ipv6_hints.empty();
  }

  HttpsRecordAddressHintsPresence presence;
  if (has_ipv4_hints && has_ipv6_hints) {
    presence = HttpsRecordAddressHintsPresence::kBoth;
  } else if (has_ipv4_hints) {
    presence = HttpsRecordAddressHintsPresence::kIPv4Only;
  } else if (has_ipv6_hints) {
    presence = HttpsRecordAddressHintsPresence::kIPv6Only;
  } else {
    presence = HttpsRecordAddressHintsPresence::kNoHints;
  }
  base::UmaHistogramEnumeration("Net.DNS.HttpsRecordAddressHints.Presence",
                                presence);

  if (has_ipv4_hints || has_ipv6_hints) {
    const bool query_outstanding =
        !is_terminal_transaction && ((has_ipv4_hints && Ipv4HintsUsable()) ||
                                     (has_ipv6_hints && Ipv6HintsUsable()));
    base::UmaHistogramBoolean(
        "Net.DNS.HttpsRecordAddressHints.AddressQueryOutstanding",
        query_outstanding);
  }
}

void DnsTaskResultsManager::ProcessDnsTaskComplete(
    const HostResolverDnsTask::Results& results) {
  MaybeStopResolutionDelayTimer();

  if (!results_->metadata_received()) {
    for (const auto& result : results) {
      if (result->type() == HostResolverInternalResult::Type::kMetadata) {
        RecordAddressHintsMetrics(result->AsMetadata().address_hints(),
                                  /*is_terminal_transaction=*/true);
        break;
      }
    }
  }
}

void DnsTaskResultsManager::RecordResolutionDelayResult(bool timedout) {
  net_log_.EndEvent(
      NetLogEventType::HOST_RESOLVER_SERVICE_ENDPOINTS_RESOLUTION_DELAY, [&]() {
        base::TimeDelta elapsed =
            base::TimeTicks::Now() - resolution_delay_start_time_;
        base::DictValue dict;
        dict.Set("timedout", timedout);
        dict.Set("elapsed", base::NumberToString(elapsed.InMilliseconds()));
        return dict;
      });
}

}  // namespace net
