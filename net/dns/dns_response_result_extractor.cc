// Copyright 2020 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/dns_response_result_extractor.h"

#include <stddef.h>
#include <stdint.h>

#include <algorithm>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <string_view>
#include <unordered_map>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/feature_list.h"
#include "base/metrics/histogram_macros.h"
#include "base/notreached.h"
#include "base/rand_util.h"
#include "base/time/clock.h"
#include "base/time/time.h"
#include "net/base/connection_endpoint_metadata.h"
#include "net/base/features.h"
#include "net/base/host_port_pair.h"
#include "net/base/ip_address.h"
#include "net/base/ip_endpoint.h"
#include "net/base/net_errors.h"
#include "net/dns/dns_names_util.h"
#include "net/dns/dns_response.h"
#include "net/dns/dns_result_policy.rs.h"
#include "net/dns/dns_util.h"
#include "net/dns/host_resolver_internal_result.h"
#include "net/dns/https_record_rdata.h"
#include "net/dns/public/dns_protocol.h"
#include "net/dns/public/dns_query_type.h"
#include "net/dns/record_parsed.h"
#include "net/dns/record_rdata.h"
#include "third_party/abseil-cpp/absl/container/flat_hash_set.h"

namespace net {
namespace {

namespace policy = dns_result_policy;
using dns_names_util::UrlCanonicalizeNameIfAble;
using ExtractionError = DnsResponseResultExtractor::ExtractionError;
using ResultsOrError = DnsResponseResultExtractor::ResultsOrError;
using Results = std::set<std::unique_ptr<HostResolverInternalResult>>;
using Records = std::vector<std::unique_ptr<const RecordParsed>>;
using Source = HostResolverInternalResult::Source;

rust::Slice<const uint8_t> Bytes(std::string_view value) {
  return base::SpanToRustSlice(base::as_byte_span(value));
}

void SaveMetricsForRequestedAdditionalHttpsRecord(const RecordParsed& record) {
  const HttpsRecordRdata* rdata = record.rdata<HttpsRecordRdata>();
  DCHECK(rdata);

  // These values are persisted to logs. Entries should not be renumbered and
  // numeric values should never be reused.
  enum class AdditionalHttpsRecordStatus {
    kMalformed = 0,  // No longer recorded.
    kAlias = 1,
    kService = 2,
    kMaxValue = kService
  };
  const auto status = rdata->IsAlias() ? AdditionalHttpsRecordStatus::kAlias
                                       : AdditionalHttpsRecordStatus::kService;
  UMA_HISTOGRAM_ENUMERATION("Net.DNS.DnsTask.AdditionalHttps.Requested",
                            status);
}

void AppendSrvTargets(const Records& records,
                      const rust::Vec<size_t>& selected,
                      std::vector<HostPortPair>& targets) {
  // Keep the native bucket traversal within each priority. The first entry in
  // each bucket receives the extra draw at zero, even when its weight is zero.
  std::unordered_map<uint16_t, absl::flat_hash_set<const SrvRecordRdata*>>
      groups;
  for (size_t index : selected) {
    const auto* srv = records[index]->rdata<SrvRecordRdata>();
    groups[srv->priority()].insert(srv);
  }
  std::vector<const SrvRecordRdata*> native_targets;
  std::vector<policy::SrvTarget> weights;
  for (const auto& [priority, group] : groups) {
    for (const auto* srv : group) {
      native_targets.push_back(srv);
      weights.push_back({priority, srv->weight()});
    }
  }
  auto ordering =
      policy::order_srv(rust::Slice<const policy::SrvTarget>(weights));
  uint32_t bound = ordering->draw_bound();
  while (bound != 0) {
    bound = ordering->pick(static_cast<uint32_t>(base::RandGenerator(bound)));
  }
  for (size_t index : policy::finish_srv(std::move(ordering))) {
    const auto* srv = native_targets[index];
    targets.emplace_back(srv->target(), srv->port());
  }
}

void AppendDataResult(const Records& records,
                      const std::vector<policy::DataRecord>& inputs,
                      DnsQueryType query_type,
                      base::Time now,
                      base::TimeTicks now_ticks,
                      Results& results) {
  const auto selection =
      policy::select_data(rust::Slice<const policy::DataRecord>(inputs));
  if (!selection.ttl.present) {
    return;
  }

  std::vector<IPEndPoint> endpoints;
  std::vector<std::string> strings;
  std::vector<HostPortPair> targets;
  if (query_type == DnsQueryType::SRV) {
    AppendSrvTargets(records, selection.records, targets);
  } else {
    for (size_t index : selection.records) {
      const auto& record = records[index];
      switch (query_type) {
        case DnsQueryType::A: {
          const auto& address = record->rdata<ARecordRdata>()->address();
          DCHECK(address.IsIPv4());
          endpoints.emplace_back(address, 0);
          break;
        }
        case DnsQueryType::AAAA: {
          const auto& address = record->rdata<AAAARecordRdata>()->address();
          DCHECK(address.IsIPv6());
          endpoints.emplace_back(address, 0);
          break;
        }
        case DnsQueryType::TXT: {
          const auto& texts = record->rdata<TxtRecordRdata>()->texts();
          CHECK(!texts.empty());
          strings.insert(strings.end(), texts.begin(), texts.end());
          break;
        }
        case DnsQueryType::PTR:
          targets.emplace_back(record->rdata<PtrRecordRdata>()->ptrdomain(), 0);
          break;
        default:
          NOTREACHED();
      }
    }
  }
  const auto ttl = base::Seconds(selection.ttl.seconds);
  results.insert(std::make_unique<HostResolverInternalDataResult>(
      records.front()->name(), query_type, now_ticks + ttl, now + ttl,
      Source::kDns, std::move(endpoints), std::move(strings),
      std::move(targets)));
}

void AppendHttpsResult(const Records& records,
                       const std::vector<std::string>& owners,
                       std::string_view original_domain_name,
                       uint16_t request_port,
                       base::Time now,
                       base::TimeTicks now_ticks,
                       Results& results) {
  using MetadataResult = HostResolverInternalMetadataResult;
  const bool collect_address_hints =
      base::FeatureList::IsEnabled(features::kUseDnsHttpsSvcbAddressHints);
  if (records.empty()) {
    return;
  }
  std::vector<std::string> targets(records.size());
  std::vector<policy::HttpsRecord> inputs(records.size());
  for (size_t i = 0; i < records.size(); ++i) {
    const auto* rdata = records[i]->rdata<HttpsRecordRdata>();
    DCHECK(rdata);
    auto& input = inputs[i];
    input.ttl = records[i]->ttl();
    input.alias = rdata->IsAlias();
    if (input.alias) {
      continue;
    }
    const auto* service = rdata->AsServiceForm();
    input.compatible = service->IsCompatible();
    if (!input.compatible) {
      continue;
    }
    targets[i] = service->service_name().empty()
                     ? owners[i]
                     : UrlCanonicalizeNameIfAble(service->service_name());
    input.owner = Bytes(owners[i]);
    input.target = Bytes(targets[i]);
    input.has_port = service->port().has_value();
    input.port = service->port().value_or(0);
    input.default_alpn = service->default_alpn();
    input.has_alpns = !service->alpn_ids().empty();
    input.has_default_alpn_id = std::ranges::contains(
        service->alpn_ids(), dns_protocol::kHttpsServiceDefaultAlpn);
  }
  const auto selection = policy::select_https(
      rust::Slice<const policy::HttpsRecord>(inputs),
      Bytes(UrlCanonicalizeNameIfAble(original_domain_name)), request_port);
  if (!selection.ttl.present) {
    return;
  }

  std::multimap<HttpsRecordPriority, ConnectionEndpointMetadata> metadatas;
  MetadataResult::AddressHintsMap address_hints;
  for (const auto& selected : selection.services) {
    const auto* service =
        records[selected.index]->rdata<HttpsRecordRdata>()->AsServiceForm();
    ConnectionEndpointMetadata metadata;
    metadata.supported_protocol_alpns = service->alpn_ids();
    if (selected.append_default_alpn) {
      metadata.supported_protocol_alpns.push_back(
          dns_protocol::kHttpsServiceDefaultAlpn);
    }
    metadata.ech_config_list = ConnectionEndpointMetadata::EchConfigList(
        service->ech_config().begin(), service->ech_config().end());
    auto& target = targets[selected.index];
    if (collect_address_hints &&
        (!service->ipv4_hint().empty() || !service->ipv6_hint().empty())) {
      auto& hints = address_hints[target];
      hints.ipv4_hints.insert(service->ipv4_hint().begin(),
                              service->ipv4_hint().end());
      hints.ipv6_hints.insert(service->ipv6_hint().begin(),
                              service->ipv6_hint().end());
    }
    metadata.target_name = std::move(target);
    metadata.trust_anchor_ids = service->trust_anchor_ids();
    metadatas.emplace(service->priority(), std::move(metadata));
  }
  const auto ttl = base::Seconds(selection.ttl.seconds);
  results.insert(std::make_unique<MetadataResult>(
      records.front()->name(), DnsQueryType::HTTPS, now_ticks + ttl, now + ttl,
      Source::kDns, std::move(metadatas), std::move(address_hints)));
}

}  // namespace

DnsResponseResultExtractor::DnsResponseResultExtractor(
    const DnsResponse& response,
    const base::Clock& clock,
    const base::TickClock& tick_clock)
    : response_(response), clock_(clock), tick_clock_(tick_clock) {}

DnsResponseResultExtractor::~DnsResponseResultExtractor() = default;

ResultsOrError DnsResponseResultExtractor::ExtractDnsResults(
    DnsQueryType query_type,
    std::string_view original_domain_name,
    uint16_t request_port) const {
  DCHECK(!original_domain_name.empty());
  if (query_type == DnsQueryType::UNSPECIFIED) {
    // The caller should create multiple transactions with specified types.
    NOTREACHED();
  }
  const DnsResponse& response = *response_;
  const base::Time now = clock_->Now();
  const base::TimeTicks now_ticks = tick_clock_->NowTicks();
  const uint16_t qtype = DnsQueryTypeToQtype(query_type);
  DCHECK_EQ(response.question_count(), 1u);
  DCHECK_EQ(qtype, response.GetSingleQType());

  Records data_records;
  Records aliases;
  std::vector<std::string> alias_owners;
  auto alias_chain = policy::new_alias_chain();
  DnsRecordParser parser = response.Parser();
  for (unsigned i = 0; i < response.answer_count(); ++i) {
    auto record = RecordParsed::CreateFrom(&parser, now);
    if (!record || !dns_names_util::IsValidDnsRecordName(record->name())) {
      return base::unexpected(ExtractionError::kMalformedRecord);
    }
    if (record->klass() != dns_protocol::kClassIN) {
      continue;
    }
    if (record->type() == dns_protocol::kTypeCNAME) {
      auto owner = UrlCanonicalizeNameIfAble(record->name());
      DCHECK(dns_names_util::IsValidDnsRecordName(owner));
      const auto* cname = record->rdata<CnameRecordRdata>();
      const auto target =
          cname ? UrlCanonicalizeNameIfAble(cname->cname()) : std::string();
      const bool target_valid =
          cname && dns_names_util::IsValidDnsRecordName(target);
      if (!alias_chain->insert(Bytes(owner), Bytes(target), target_valid,
                               aliases.size())) {
        return base::unexpected(ExtractionError::kMultipleCnames);
      }
      alias_owners.push_back(std::move(owner));
      aliases.push_back(std::move(record));
    } else if (record->type() == qtype) {
      data_records.push_back(std::move(record));
    }
  }

  std::vector<std::string> owners;
  owners.reserve(data_records.size());
  std::vector<policy::DataRecord> data_inputs;
  data_inputs.reserve(data_records.size());
  // The reserved owner storage stays stable while the policy borrows its bytes.
  for (const auto& record : data_records) {
    const auto& owner =
        owners.emplace_back(UrlCanonicalizeNameIfAble(record->name()));
    bool has_payload = true;
    if (query_type == DnsQueryType::PTR) {
      has_payload = !record->rdata<PtrRecordRdata>()->ptrdomain().empty();
    } else if (query_type == DnsQueryType::SRV) {
      has_payload = !record->rdata<SrvRecordRdata>()->target().empty();
    }
    data_inputs.push_back({Bytes(owner), record->ttl(), has_payload});
  }
  const auto names = alias_chain->validate(
      Bytes(UrlCanonicalizeNameIfAble(response.GetSingleDottedName())),
      rust::Slice<const policy::DataRecord>(data_inputs));
  switch (names.error) {
    case policy::AnswerError::Ok:
      break;
    case policy::AnswerError::MalformedCname:
      return base::unexpected(ExtractionError::kMalformedCname);
    case policy::AnswerError::NameMismatch:
      return base::unexpected(ExtractionError::kNameMismatch);
    case policy::AnswerError::BadAliasChain:
      return base::unexpected(ExtractionError::kBadAliasChain);
  }

  Results results;
  for (size_t index : names.alias_order) {
    const auto& record = aliases[index];
    const auto ttl = base::Seconds(record->ttl());
    results.insert(std::make_unique<HostResolverInternalAliasResult>(
        alias_owners[index], query_type, now_ticks + ttl, now + ttl,
        Source::kDns, record->rdata<CnameRecordRdata>()->cname()));
  }

  std::vector<uint32_t> soa_ttls;
  for (unsigned i = 0; i < response.authority_count(); ++i) {
    DnsResourceRecord record;
    if (!parser.ReadRecord(&record)) {
      break;
    }
    if (record.type == dns_protocol::kTypeSOA) {
      soa_ttls.push_back(record.ttl);
    }
  }
  const auto negative_ttl =
      policy::negative_ttl(response.rcode(), !data_records.empty(),
                           rust::Slice<const uint32_t>(soa_ttls));
  if (negative_ttl.present) {
    const auto ttl = base::Seconds(negative_ttl.seconds);
    results.insert(std::make_unique<HostResolverInternalErrorResult>(
        std::string(names.final_name.begin(), names.final_name.end()),
        query_type, now_ticks + ttl, now + ttl, Source::kDns,
        ERR_NAME_NOT_RESOLVED));
  }

  for (unsigned i = 0; i < response.additional_answer_count(); ++i) {
    auto record = RecordParsed::CreateFrom(&parser, base::Time::Now());
    if (record && record->klass() == dns_protocol::kClassIN &&
        record->type() == dns_protocol::kTypeHttps &&
        query_type == DnsQueryType::HTTPS) {
      SaveMetricsForRequestedAdditionalHttpsRecord(*record);
    }
  }
  if (query_type == DnsQueryType::HTTPS) {
    AppendHttpsResult(data_records, owners, original_domain_name, request_port,
                      now, now_ticks, results);
  } else {
    AppendDataResult(data_records, data_inputs, query_type, now, now_ticks,
                     results);
  }
  return results;
}

}  // namespace net
