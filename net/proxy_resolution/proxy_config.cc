// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/proxy_resolution/proxy_config.h"

#include <memory>
#include <utility>

#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span_rust.h"
#include "base/json/values_util.h"
#include "base/notreached.h"
#include "base/values.h"
#include "build/buildflag.h"
#include "net/base/proxy_server.h"
#include "net/base/proxy_string_util.h"
#include "net/net_buildflags.h"
#include "net/proxy_resolution/proxy_info.h"
#include "net/proxy_resolution/proxy_rules.rs.h"

namespace net {

namespace {

// If |proxies| is non-empty, sets it in |dict| under the key |name|.
void AddProxyListToValue(const char* name,
                         const ProxyList& proxies,
                         base::DictValue* dict) {
  if (!proxies.IsEmpty()) {
    dict->Set(name, proxies.ToValue());
  }
}

// Resolve Rust's list ID against the live lists, including those populated by
// system proxy configuration without parsing a rule string.
ProxyList ProxyConfig::ProxyRules::* GetProxyListMember(
    proxy_rules::ListId id) {
  using proxy_rules::ListId;
  switch (id) {
    case ListId::None:
      return nullptr;
    case ListId::Single:
      return &ProxyConfig::ProxyRules::single_proxies;
    case ListId::Http:
      return &ProxyConfig::ProxyRules::proxies_for_http;
    case ListId::Https:
      return &ProxyConfig::ProxyRules::proxies_for_https;
    case ListId::Ftp:
      return &ProxyConfig::ProxyRules::proxies_for_ftp;
    case ListId::Fallback:
      return &ProxyConfig::ProxyRules::fallback_proxies;
  }
  NOTREACHED();
}

}  // namespace

ProxyConfig::ProxyRules::ProxyRules() = default;

ProxyConfig::ProxyRules::ProxyRules(const ProxyRules& other) = default;

ProxyConfig::ProxyRules::~ProxyRules() = default;

void ProxyConfig::ProxyRules::Apply(const GURL& url, ProxyInfo* result) const {
  if (empty()) {
    result->UseDirect();
    return;
  }

  if (bypass_rules.Matches(url, reverse_bypass)) {
    result->UseDirectWithBypassedProxy();
    return;
  }

  switch (type) {
    case ProxyRules::Type::PROXY_LIST: {
      result->UseProxyList(single_proxies);
      return;
    }
    case ProxyRules::Type::PROXY_LIST_PER_SCHEME: {
      const ProxyList* entry = MapUrlSchemeToProxyList(url.GetScheme());
      if (entry) {
        result->UseProxyList(*entry);
      } else {
        // We failed to find a matching proxy server for the current URL
        // scheme. Default to direct.
        result->UseDirect();
      }
      return;
    }
    default: {
      NOTREACHED();
    }
  }
}

void ProxyConfig::ProxyRules::ParseFromString(std::string_view input,
                                              bool allow_bracketed_proxy_chains,
                                              bool is_quic_allowed) {
  // Reset.
  type = Type::EMPTY;
  single_proxies = ProxyList();
  proxies_for_http = ProxyList();
  proxies_for_https = ProxyList();
  proxies_for_ftp = ProxyList();
  fallback_proxies = ProxyList();

#if !BUILDFLAG(ENABLE_BRACKETED_PROXY_URIS)
  // `allow_multi_proxy_chains` can only be true in non-release builds;
  CHECK(!allow_bracketed_proxy_chains);
#endif  // !BUILDFLAG(ENABLE_BRACKETED_PROXY_URIS)

#if !BUILDFLAG(ENABLE_QUIC_PROXY_SUPPORT)
  CHECK(!is_quic_allowed);
#endif  // BUILDFLAG(ENABLE_QUIC_PROXY_SUPPORT)

  const auto parsed = proxy_rules::parse_proxy_rules(
      base::SpanToRustSlice(base::as_byte_span(input)));
  switch (parsed.kind) {
    case proxy_rules::RuleType::Empty:
      type = Type::EMPTY;
      break;
    case proxy_rules::RuleType::Single:
      type = Type::PROXY_LIST;
      break;
    case proxy_rules::RuleType::PerScheme:
      type = Type::PROXY_LIST_PER_SCHEME;
      break;
  }

  for (const auto& entry : parsed.entries) {
    const auto list = GetProxyListMember(entry.list);
    CHECK(list);
    const auto default_scheme =
        entry.default_scheme == proxy_rules::DefaultScheme::Socks4
            ? ProxyServer::SCHEME_SOCKS4
            : ProxyServer::SCHEME_HTTP;
    const std::string_view uri = input.substr(entry.offset, entry.length);
    (this->*list)
        .AddProxyChain(
            allow_bracketed_proxy_chains
                ? MultiProxyUrisToProxyChain(uri, default_scheme,
                                             is_quic_allowed)
                : ProxyUriToProxyChain(uri, default_scheme, is_quic_allowed));
  }
}

const ProxyList* ProxyConfig::ProxyRules::MapUrlSchemeToProxyList(
    const std::string& url_scheme) const {
  DCHECK_EQ(Type::PROXY_LIST_PER_SCHEME, type);
  const auto list = GetProxyListMember(proxy_rules::select_proxy_list(
      base::SpanToRustSlice(base::as_byte_span(url_scheme)),
      {.http = !proxies_for_http.IsEmpty(),
       .https = !proxies_for_https.IsEmpty(),
       .ftp = !proxies_for_ftp.IsEmpty(),
       .fallback = !fallback_proxies.IsEmpty()}));
  return list ? &(this->*list) : nullptr;
}

bool ProxyConfig::ProxyRules::Equals(const ProxyRules& other) const {
  return type == other.type && single_proxies.Equals(other.single_proxies) &&
         proxies_for_http.Equals(other.proxies_for_http) &&
         proxies_for_https.Equals(other.proxies_for_https) &&
         proxies_for_ftp.Equals(other.proxies_for_ftp) &&
         fallback_proxies.Equals(other.fallback_proxies) &&
         bypass_rules == other.bypass_rules &&
         reverse_bypass == other.reverse_bypass;
}

ProxyConfig::ProxyOverrideRule::ProxyOverrideRule() = default;
ProxyConfig::ProxyOverrideRule::ProxyOverrideRule(
    const ProxyConfig::ProxyOverrideRule& other) = default;
ProxyConfig::ProxyOverrideRule& ProxyConfig::ProxyOverrideRule::operator=(
    const ProxyOverrideRule& other) = default;
ProxyConfig::ProxyOverrideRule::ProxyOverrideRule(ProxyOverrideRule&& other) =
    default;
ProxyConfig::ProxyOverrideRule& ProxyConfig::ProxyOverrideRule::operator=(
    ProxyOverrideRule&& other) = default;
ProxyConfig::ProxyOverrideRule::~ProxyOverrideRule() = default;

bool ProxyConfig::ProxyOverrideRule::operator==(
    const ProxyOverrideRule& other) const {
  return destination_matchers == other.destination_matchers &&
         exclude_destination_matchers == other.exclude_destination_matchers &&
         dns_conditions == other.dns_conditions &&
         proxy_list.Equals(other.proxy_list);
}

base::DictValue ProxyConfig::ProxyOverrideRule::ToDict() const {
  base::DictValue dict;
  dict.Set("destination_matchers", destination_matchers.ToString());
  dict.Set("proxy_list", proxy_list.ToValue());

  base::ListValue dns_conditions_value;
  for (const auto& dns_condition : dns_conditions) {
    dns_conditions_value.Append(dns_condition.ToDict());
  }

  dict.Set("dns_conditions", std::move(dns_conditions_value));
  return dict;
}

bool ProxyConfig::ProxyOverrideRule::MatchesDestination(const GURL& url) const {
  return destination_matchers.Matches(url) &&
         !exclude_destination_matchers.Matches(url);
}

bool ProxyConfig::ProxyOverrideRule::DnsProbeCondition::operator==(
    const DnsProbeCondition& other) const = default;

base::DictValue ProxyConfig::ProxyOverrideRule::DnsProbeCondition::ToDict()
    const {
  base::DictValue dict;
  dict.Set("host", host.Serialize());

  std::string_view result_str;
  switch (result) {
    case DnsProbeCondition::Result::kNotFound:
      result_str = "NotFound";
      break;
    case DnsProbeCondition::Result::kResolved:
      result_str = "Resolved";
      break;
  }
  dict.Set("result", result_str);
  return dict;
}

ProxyConfig::ProxyConfig() = default;

ProxyConfig::ProxyConfig(const ProxyConfig& config) = default;

ProxyConfig::ProxyConfig(ProxyConfig&& config) = default;

ProxyConfig& ProxyConfig::operator=(const ProxyConfig& config) = default;

ProxyConfig& ProxyConfig::operator=(ProxyConfig&& config) = default;

ProxyConfig::~ProxyConfig() = default;

bool ProxyConfig::Equals(const ProxyConfig& other) const {
  return dynamic_routing_config_ == other.dynamic_routing_config_ &&
         EqualsIgnoringDynamicRouting(other);
}

bool ProxyConfig::EqualsIgnoringDynamicRouting(const ProxyConfig& other) const {
  return proxy_override_rules_ == other.proxy_override_rules_ &&
         auto_detect_ == other.auto_detect_ && pac_url_ == other.pac_url_ &&
         pac_mandatory_ == other.pac_mandatory_ &&
         from_system_ == other.from_system_ &&
         proxy_rules_.Equals(other.proxy_rules());
}

bool ProxyConfig::HasAutomaticSettings() const {
  return auto_detect_ || has_pac_url();
}

void ProxyConfig::ClearAutomaticSettings() {
  auto_detect_ = false;
  pac_url_ = GURL();
}

base::Value ProxyConfig::ToValue() const {
  base::DictValue dict;

  // Output the automatic settings.
  if (auto_detect_) {
    dict.Set("auto_detect", auto_detect_);
  }
  if (has_pac_url()) {
    dict.Set("pac_url", pac_url_.possibly_invalid_spec());
    if (pac_mandatory_) {
      dict.Set("pac_mandatory", pac_mandatory_);
    }
  }
  if (from_system_) {
    dict.Set("from_system", from_system_);
  }

  // Output the manual settings.
  if (proxy_rules_.type != ProxyRules::Type::EMPTY) {
    switch (proxy_rules_.type) {
      case ProxyRules::Type::PROXY_LIST:
        AddProxyListToValue("single_proxy", proxy_rules_.single_proxies, &dict);
        break;
      case ProxyRules::Type::PROXY_LIST_PER_SCHEME: {
        base::DictValue dict2;
        AddProxyListToValue("http", proxy_rules_.proxies_for_http, &dict2);
        AddProxyListToValue("https", proxy_rules_.proxies_for_https, &dict2);
        AddProxyListToValue("ftp", proxy_rules_.proxies_for_ftp, &dict2);
        AddProxyListToValue("fallback", proxy_rules_.fallback_proxies, &dict2);
        dict.Set("proxy_per_scheme", std::move(dict2));
        break;
      }
      default:
        NOTREACHED();
    }

    // Output the bypass rules.
    const ProxyHostMatchingRules& bypass = proxy_rules_.bypass_rules;
    if (!bypass.rules().empty()) {
      if (proxy_rules_.reverse_bypass) {
        dict.Set("reverse_bypass", true);
      }

      base::ListValue list;

      for (const auto& bypass_rule : bypass.rules()) {
        list.Append(bypass_rule->ToString());
      }

      dict.Set("bypass_list", std::move(list));
    }
  }

  // Output override rules.
  if (!proxy_override_rules_.empty()) {
    base::ListValue override_rules;
    for (const auto& override_rule : proxy_override_rules_) {
      override_rules.Append(override_rule.ToDict());
    }
    dict.Set("override_rules", std::move(override_rules));
  }

  // Output dynamic routing config.
  if (!dynamic_routing_config_.routing_rules.empty() ||
      dynamic_routing_config_.is_update_in_progress) {
    base::DictValue config_dict;
    if (dynamic_routing_config_.is_update_in_progress) {
      config_dict.Set("is_update_in_progress", true);
    }
    base::ListValue rules_list;
    for (const auto& rule : dynamic_routing_config_.routing_rules) {
      base::DictValue rule_dict;
      base::ListValue matchers_list;
      for (const auto& rule_str : rule.destination_matchers.rules()) {
        matchers_list.Append(rule_str->ToString());
      }
      rule_dict.Set("destination_matchers", std::move(matchers_list));
      rule_dict.Set("proxy_list", rule.proxy_list.ToValue());
      rules_list.Append(std::move(rule_dict));
    }
    config_dict.Set("routing_rules", std::move(rules_list));
    dict.Set("dynamic_routing_config", std::move(config_dict));
  }

  return base::Value(std::move(dict));
}

ProxyConfig::DynamicRoutingRule::DynamicRoutingRule() = default;
ProxyConfig::DynamicRoutingRule::DynamicRoutingRule(
    const DynamicRoutingRule& other) = default;
ProxyConfig::DynamicRoutingRule& ProxyConfig::DynamicRoutingRule::operator=(
    const DynamicRoutingRule& other) = default;
ProxyConfig::DynamicRoutingRule::DynamicRoutingRule(
    DynamicRoutingRule&& other) = default;
ProxyConfig::DynamicRoutingRule& ProxyConfig::DynamicRoutingRule::operator=(
    DynamicRoutingRule&& other) = default;
ProxyConfig::DynamicRoutingRule::~DynamicRoutingRule() = default;

bool ProxyConfig::DynamicRoutingRule::operator==(
    const DynamicRoutingRule& other) const {
  return destination_matchers == other.destination_matchers &&
         proxy_list.Equals(other.proxy_list);
}

base::DictValue ProxyConfig::DynamicRoutingRule::ToDict() const {
  base::DictValue dict;
  dict.Set("destination_matchers", destination_matchers.ToString());
  dict.Set("proxy_list", proxy_list.ToValue());
  return dict;
}

bool ProxyConfig::DynamicRoutingRule::MatchesDestination(
    const GURL& url) const {
  return destination_matchers.Matches(url);
}

ProxyConfig::DynamicRoutingConfig::DynamicRoutingConfig() = default;
ProxyConfig::DynamicRoutingConfig::DynamicRoutingConfig(
    const DynamicRoutingConfig& other) = default;
ProxyConfig::DynamicRoutingConfig& ProxyConfig::DynamicRoutingConfig::operator=(
    const DynamicRoutingConfig& other) = default;
ProxyConfig::DynamicRoutingConfig::DynamicRoutingConfig(
    DynamicRoutingConfig&& other) = default;
ProxyConfig::DynamicRoutingConfig& ProxyConfig::DynamicRoutingConfig::operator=(
    DynamicRoutingConfig&& other) = default;
ProxyConfig::DynamicRoutingConfig::~DynamicRoutingConfig() = default;

}  // namespace net
