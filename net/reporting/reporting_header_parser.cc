// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/reporting/reporting_header_parser.h"

#include <cstdint>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/containers/span.h"
#include "base/time/time.h"
#include "base/values.h"
#include "net/base/isolation_info.h"
#include "net/base/network_anonymization_key.h"
#include "net/base/registry_controlled_domains/registry_controlled_domain.h"
#include "net/reporting/reporting_cache.h"
#include "net/reporting/reporting_context.h"
#include "net/reporting/reporting_delegate.h"
#include "net/reporting/reporting_endpoint.h"
#include "net/reporting/reporting_header_parser.rs.h"
#include "net/reporting/reporting_target_type.h"

namespace net {

namespace {

const char kUrlKey[] = "url";
const char kIncludeSubdomainsKey[] = "include_subdomains";
const char kEndpointsKey[] = "endpoints";
const char kGroupKey[] = "group";
const char kDefaultGroupName[] = "default";
const char kMaxAgeKey[] = "max_age";
const char kPriorityKey[] = "priority";
const char kWeightKey[] = "weight";

namespace parser = reporting_header_parser;

std::optional<GURL> ResolveEndpoint(const std::string& value,
                                    const url::Origin& origin,
                                    bool is_document_endpoint) {
  const auto bytes = base::as_byte_span(value);
  switch (parser::endpoint_url_action(
      rust::Slice<const uint8_t>(bytes.data(), bytes.size()),
      is_document_endpoint)) {
    case parser::UrlAction::Reject:
      return std::nullopt;
    case parser::UrlAction::Resolve:
      return origin.GetURL().Resolve(value);
    case parser::UrlAction::Parse:
      return GURL(value);
  }
  return std::nullopt;
}

int ReadEndpointParameter(const base::DictValue& dict,
                          std::string_view key,
                          int default_value) {
  const base::Value* value = dict.Find(key);
  return value ? value->GetIfInt().value_or(-1) : default_value;
}

std::optional<ReportingEndpoint::EndpointInfo> ParseEndpoint(
    ReportingDelegate* delegate,
    const url::Origin& origin,
    const std::string& value,
    const base::DictValue* report_to_fields) {
  std::optional<GURL> url = ResolveEndpoint(
      value, origin, /*is_document_endpoint=*/!report_to_fields);
  if (!url) {
    return std::nullopt;
  }
  const bool valid = url->is_valid();
  if (!parser::valid_endpoint_url(valid,
                                  valid && url->SchemeIsCryptographic())) {
    return std::nullopt;
  }

  ReportingEndpoint::EndpointInfo info;
  info.url = std::move(*url);
  if (report_to_fields) {
    info.priority =
        ReadEndpointParameter(*report_to_fields, kPriorityKey, info.priority);
    if (!parser::valid_endpoint_parameter(info.priority)) {
      return std::nullopt;
    }
    info.weight =
        ReadEndpointParameter(*report_to_fields, kWeightKey, info.weight);
    if (!parser::valid_endpoint_parameter(info.weight)) {
      return std::nullopt;
    }
  }

  if (!delegate->CanSetClient(origin, info.url)) {
    return std::nullopt;
  }
  return info;
}

bool ProcessEndpointGroup(
    ReportingDelegate* delegate,
    ReportingCache* cache,
    const NetworkAnonymizationKey& network_anonymization_key,
    const url::Origin& origin,
    const base::Value& value,
    ReportingEndpointGroup* group) {
  const base::DictValue* dict = value.GetIfDict();
  if (!dict) {
    return false;
  }

  const base::Value* name_value = dict->Find(kGroupKey);
  const std::string* name = name_value ? name_value->GetIfString() : nullptr;
  const bool valid_name = !name_value || name;
  const int ttl = valid_name ? dict->FindInt(kMaxAgeKey).value_or(-1) : -1;
  const auto action = parser::report_to_group_action(ttl);
  if (action == parser::GroupAction::Ignore) {
    return false;
  }

  group->group_key = ReportingEndpointGroupKey(
      network_anonymization_key, origin, name ? *name : kDefaultGroupName,
      ReportingTargetType::kDeveloper);
  if (action == parser::GroupAction::Remove) {
    cache->RemoveEndpointGroup(group->group_key);
    return false;
  }
  group->ttl = base::Seconds(ttl);

  const bool include_subdomains =
      dict->FindBool(kIncludeSubdomainsKey).value_or(false);
  const bool has_registry =
      include_subdomains &&
      !registry_controlled_domains::GetRegistry(
           origin.GetURL(),
           registry_controlled_domains::INCLUDE_UNKNOWN_REGISTRIES,
           registry_controlled_domains::INCLUDE_PRIVATE_REGISTRIES)
           .empty();
  switch (parser::subdomain_action(include_subdomains, has_registry)) {
    case parser::SubdomainAction::Reject:
      return false;
    case parser::SubdomainAction::Include:
      group->include_subdomains = OriginSubdomains::INCLUDE;
      break;
    case parser::SubdomainAction::Exclude:
      break;
  }

  const base::ListValue* endpoint_list = dict->FindList(kEndpointsKey);
  if (!endpoint_list) {
    return false;
  }
  for (const base::Value& endpoint : *endpoint_list) {
    const base::DictValue* fields = endpoint.GetIfDict();
    const std::string* url = fields ? fields->FindString(kUrlKey) : nullptr;
    if (url) {
      auto info = ParseEndpoint(delegate, origin, *url, fields);
      if (info) {
        group->endpoints.push_back(std::move(*info));
      }
    }
  }

  if (group->endpoints.empty()) {
    cache->RemoveEndpointGroup(group->group_key);
    return false;
  }
  return true;
}

}  // namespace

std::optional<base::flat_map<std::string, std::string>> ParseReportingEndpoints(
    const std::string& header) {
  // Ignore empty header values.
  if (header.empty()) {
    return std::nullopt;
  }
  std::optional<structured_headers::Dictionary> header_dict =
      structured_headers::ParseDictionary(header);
  if (!header_dict) {
    return std::nullopt;
  }
  base::flat_map<std::string, std::string> parsed_header;
  for (const structured_headers::DictionaryMember& entry : *header_dict) {
    const net::structured_headers::ParameterizedItem* item =
        entry.second.GetIfItem();
    const std::string* endpoint_url_string =
        item ? item->item.GetIfString() : nullptr;
    if (!endpoint_url_string) {
      return std::nullopt;
    }
    parsed_header[entry.first] = *endpoint_url_string;
  }
  return parsed_header;
}

// static
void ReportingHeaderParser::ParseReportToHeader(
    ReportingContext* context,
    const NetworkAnonymizationKey& network_anonymization_key,
    const url::Origin& origin,
    const base::ListValue& list) {
  DCHECK(GURL::SchemeIsCryptographic(origin.scheme()));

  ReportingDelegate* delegate = context->delegate();
  ReportingCache* cache = context->cache();

  std::vector<ReportingEndpointGroup> parsed_header;

  for (const auto& group_value : list) {
    ReportingEndpointGroup parsed_endpoint_group;
    if (ProcessEndpointGroup(delegate, cache, network_anonymization_key, origin,
                             group_value, &parsed_endpoint_group)) {
      parsed_header.push_back(std::move(parsed_endpoint_group));
    }
  }

  // Remove the client if it has no valid endpoint groups.
  if (parsed_header.empty()) {
    cache->RemoveClient(network_anonymization_key, origin);
    return;
  }

  cache->OnParsedHeader(network_anonymization_key, origin,
                        std::move(parsed_header));
}

// static
void ReportingHeaderParser::ProcessParsedReportingEndpointsHeader(
    ReportingContext* context,
    const base::UnguessableToken& reporting_source,
    const IsolationInfo& isolation_info,
    const NetworkAnonymizationKey& network_anonymization_key,
    const url::Origin& origin,
    base::flat_map<std::string, std::string> header) {
  DCHECK(GURL::SchemeIsCryptographic(origin.scheme()));
  DCHECK(!reporting_source.is_empty());
  DCHECK(network_anonymization_key.IsEmpty() ||
         network_anonymization_key ==
             isolation_info.network_anonymization_key());

  ReportingDelegate* delegate = context->delegate();
  ReportingCache* cache = context->cache();

  std::vector<ReportingEndpoint> parsed_header;

  for (const auto& [name, url] : header) {
    auto info =
        ParseEndpoint(delegate, origin, url, /*report_to_fields=*/nullptr);
    if (info) {
      parsed_header.emplace_back(
          ReportingEndpointGroupKey(network_anonymization_key, reporting_source,
                                    origin, name,
                                    ReportingTargetType::kDeveloper),
          *info);
    }
  }

  if (parsed_header.empty()) {
    return;
  }

  cache->OnParsedReportingEndpointsHeader(reporting_source, isolation_info,
                                          std::move(parsed_header));
}

}  // namespace net
