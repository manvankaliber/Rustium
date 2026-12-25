// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/proxy_resolution/proxy_list.h"

#include <algorithm>
#include <cstdint>
#include <utility>

#include "base/check.h"
#include "base/time/time.h"
#include "base/values.h"
#include "net/base/proxy_chain.h"
#include "net/base/proxy_server.h"
#include "net/base/proxy_string_util.h"
#include "net/base/proxy_value_rust_ffi.h"
#include "net/log/net_log.h"
#include "net/log/net_log_event_type.h"
#include "net/log/net_log_with_source.h"
#include "net/proxy_resolution/proxy_list.rs.h"

using base::TimeTicks;

namespace net {

ProxyList::ProxyList() = default;

ProxyList::ProxyList(const ProxyList& other) = default;

ProxyList::ProxyList(ProxyList&& other) = default;

ProxyList& ProxyList::operator=(const ProxyList& other) = default;

ProxyList& ProxyList::operator=(ProxyList&& other) = default;

ProxyList::~ProxyList() = default;

void ProxyList::Set(const std::string& proxy_uri_list) {
  SetFromString(proxy_uri_list, /*pac=*/false);
}

void ProxyList::SetSingleProxyChain(ProxyChain proxy_chain) {
  Clear();
  AddProxyChain(std::move(proxy_chain));
}

void ProxyList::SetSingleProxyServer(ProxyServer proxy_server) {
  Clear();
  AddProxyServer(std::move(proxy_server));
}

void ProxyList::AddProxyChain(ProxyChain proxy_chain) {
  // Silently discard malformed inputs.
  if (proxy_chain.IsValid()) {
    proxy_chains_.emplace_back(std::move(proxy_chain));
  }
}

void ProxyList::AddProxyServer(ProxyServer proxy_server) {
  AddProxyChain(ProxyChain(std::move(proxy_server)));
}

void ProxyList::DeprioritizeBadProxyChains(
    const ProxyRetryInfoMap& proxy_retry_info,
    bool remove_bad_proxy_chains) {
  if (proxy_retry_info.empty() || proxy_chains_.empty()) {
    return;
  }

  std::vector<uint8_t> bad;
  bad.reserve(proxy_chains_.size());
  for (const auto& chain : proxy_chains_) {
    const auto info = proxy_retry_info.find(chain);
    // Sample the clock once per cache hit, in the original lookup order.
    bad.push_back(info != proxy_retry_info.end() &&
                  info->second.bad_until >= TimeTicks::Now());
  }

  const auto order = proxy_list::retry_order(rust::Slice<const uint8_t>(bad),
                                             remove_bad_proxy_chains);
  if (!order.changed) {
    return;
  }

  std::vector<ProxyChain> reordered;
  reordered.reserve(order.indices.size());
  for (size_t index : order.indices) {
    reordered.push_back(std::move(proxy_chains_[index]));
  }
  proxy_chains_.swap(reordered);
}

void ProxyList::RemoveProxiesWithoutScheme(int scheme_bit_field) {
  if (proxy_chains_.empty()) {
    return;
  }

  std::vector<int32_t> schemes;
  std::vector<size_t> chain_ends;
  schemes.reserve(proxy_chains_.size());
  chain_ends.reserve(proxy_chains_.size());
  for (const auto& chain : proxy_chains_) {
    for (const auto& server : chain.proxy_servers()) {
      schemes.push_back(server.scheme());
    }
    chain_ends.push_back(schemes.size());
  }

  const auto keep = proxy_list::scheme_matches(
      rust::Slice<const int32_t>(schemes),
      rust::Slice<const size_t>(chain_ends), scheme_bit_field);
  auto next = keep.begin();
  std::erase_if(proxy_chains_, [&](const ProxyChain&) { return !*next++; });
}

void ProxyList::Clear() {
  proxy_chains_.clear();
}

bool ProxyList::IsEmpty() const {
  return proxy_chains_.empty();
}

size_t ProxyList::size() const {
  return proxy_chains_.size();
}

// Returns true if |*this| lists the same proxy chains as |other|.
bool ProxyList::Equals(const ProxyList& other) const {
  if (size() != other.size()) {
    return false;
  }
  return proxy_chains_ == other.proxy_chains_;
}

const ProxyChain& ProxyList::First() const {
  CHECK(!proxy_chains_.empty());
  return proxy_chains_[0];
}

const std::vector<ProxyChain>& ProxyList::AllChains() const {
  return proxy_chains_;
}

void ProxyList::SetFromPacString(const std::string& pac_string) {
  SetFromString(pac_string, /*pac=*/true);
}

void ProxyList::SetFromString(const std::string& input, bool pac) {
  Clear();
  const auto entries = proxy_list::parse_list(
      proxy_value_rust::Bytes(input), pac, proxy_value_rust::QuicEnabled(),
      proxy_value_rust::MultiEnabled());
  proxy_chains_.reserve(entries.size());
  for (const auto& entry : entries) {
    if (!entry.has_server) {
      proxy_chains_.push_back(ProxyChain::Direct());
      continue;
    }
    proxy_chains_.emplace_back(
        static_cast<ProxyServer::Scheme>(entry.scheme),
        HostPortPair(proxy_value_rust::String(entry.host), entry.port));
  }
}

std::string ProxyList::ToPacString() const {
  std::string proxy_list;
  for (const ProxyChain& proxy_chain : proxy_chains_) {
    if (!proxy_list.empty()) {
      proxy_list += ";";
    }
    CHECK(!proxy_chain.is_multi_proxy());
    proxy_list += proxy_chain.is_direct()
                      ? "DIRECT"
                      : ProxyServerToPacResultElement(proxy_chain.First());
  }
  return proxy_list;
}

std::string ProxyList::ToDebugString() const {
  std::string proxy_list;

  for (const ProxyChain& proxy_chain : proxy_chains_) {
    if (!proxy_list.empty()) {
      proxy_list += ";";
    }
    if (proxy_chain.is_multi_proxy()) {
      proxy_list += proxy_chain.ToDebugString();
    } else {
      proxy_list += proxy_chain.is_direct()
                        ? "DIRECT"
                        : ProxyServerToPacResultElement(proxy_chain.First());
    }
  }
  return proxy_list;
}

base::Value ProxyList::ToValue() const {
  base::ListValue list;
  for (const auto& proxy_chain : proxy_chains_) {
    if (proxy_chain.is_direct()) {
      list.Append("direct://");
    } else {
      list.Append(proxy_chain.ToDebugString());
    }
  }
  return base::Value(std::move(list));
}

bool ProxyList::Fallback(ProxyRetryInfoMap* proxy_retry_info,
                         int net_error,
                         const NetLogWithSource& net_log) {
  CHECK(!proxy_chains_.empty());

  auto first_chain = std::move(proxy_chains_.front());
  proxy_chains_.erase(proxy_chains_.begin());

  if (!first_chain.is_direct()) {
    net_log.AddEventWithStringParams(NetLogEventType::PROXY_LIST_FALLBACK,
                                     "bad_proxy_chain",
                                     first_chain.ToDebugString());

    // By default, proxy chains are not retried for 5 minutes.
    static constexpr base::TimeDelta kDefaultRetryDelay = base::Minutes(5);
    TimeTicks bad_until = TimeTicks::Now() + kDefaultRetryDelay;
    auto iter = proxy_retry_info->find(first_chain);
    if (iter == proxy_retry_info->end() || bad_until > iter->second.bad_until) {
      ProxyRetryInfo retry_info;
      retry_info.bad_until = bad_until;
      retry_info.net_error = net_error;
      (*proxy_retry_info)[std::move(first_chain)] = std::move(retry_info);
    }
  }

  return !proxy_chains_.empty();
}

}  // namespace net
