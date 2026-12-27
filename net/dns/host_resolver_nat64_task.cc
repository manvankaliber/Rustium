// Copyright 2022 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/host_resolver_nat64_task.h"

#include <algorithm>
#include <memory>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include "base/check_op.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/functional/callback.h"
#include "base/location.h"
#include "base/memory/raw_ptr.h"
#include "base/notreached.h"
#include "base/strings/string_util.h"
#include "base/task/sequenced_task_runner.h"
#include "base/task/single_thread_task_runner.h"
#include "base/time/time.h"
#include "net/base/address_list.h"
#include "net/base/host_port_pair.h"
#include "net/base/ip_endpoint.h"
#include "net/base/net_errors.h"
#include "net/base/network_handle.h"
#include "net/dns/dns_network_nat64.rs.h"
#include "net/dns/host_resolver.h"
#include "net/dns/host_resolver_internal_result.h"
#include "net/dns/host_resolver_manager.h"
#include "net/dns/public/dns_query_type.h"

namespace net {

HostResolverNat64Task::HostResolverNat64Task(
    std::string_view hostname,
    NetworkAnonymizationKey network_anonymization_key,
    handles::NetworkHandle target_network,
    NetLogWithSource net_log,
    ResolveContext* resolve_context,
    base::WeakPtr<HostResolverManager> resolver,
    RequestPriority priority)
    : hostname_(hostname),
      network_anonymization_key_(std::move(network_anonymization_key)),
      target_network_(target_network),
      net_log_(std::move(net_log)),
      resolve_context_(resolve_context),
      resolver_(std::move(resolver)),
      priority_(priority) {}

HostResolverNat64Task::~HostResolverNat64Task() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
}

void HostResolverNat64Task::Start(CallbackType completion_callback) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!completion_callback_);
  CHECK(completion_callback);
  completion_callback_ = std::move(completion_callback);
  const int result = StartProbe();
  if (result != ERR_IO_PENDING) {
    HostResolver::GetTaskRunner(priority_)->PostTask(
        FROM_HERE,
        base::BindOnce(std::move(completion_callback_), MakeResult(result)));
  }
}

int HostResolverNat64Task::StartProbe() {
  HostResolver::ResolveHostParameters parameters;
  parameters.dns_query_type = DnsQueryType::AAAA;

  if (!resolver_) {
    return ERR_FAILED;
  }

  request_ipv4onlyarpa_ = resolver_->CreateRequest(
      HostPortPair("ipv4only.arpa", 80), network_anonymization_key_,
      target_network_, net_log_, parameters, resolve_context_);

  return request_ipv4onlyarpa_->Start(base::BindOnce(
      &HostResolverNat64Task::OnIOComplete, weak_ptr_factory_.GetWeakPtr()));
}

std::unique_ptr<HostResolverInternalResult> HostResolverNat64Task::MakeResult(
    int result) const {
  IPAddress ipv4_address;
  const bool is_ip = ipv4_address.AssignFromIPLiteral(hostname_);
  DCHECK(is_ip);

  auto synthesis = dns_nat64::new_synthesis(
      base::SpanToRustSlice(ipv4_address.bytes().span()));
  if (result == OK) {
    for (const auto& endpoints : request_ipv4onlyarpa_->GetEndpointResults()) {
      for (const IPEndPoint& endpoint : endpoints.ip_endpoints) {
        DCHECK(endpoint.address().IsIPv6());
        synthesis->add_answer(
            base::SpanToRustSlice(endpoint.address().bytes().span()));
      }
    }
  }

  std::vector<IPEndPoint> addresses;
  for (const auto& address : synthesis->finish()) {
    addresses.emplace_back(
        IPAddress(base::span(address.bytes).first(address.length)), 0);
  }

  // The DNS probe owns the TTL. Synthesized results are not cached separately.
  return std::make_unique<HostResolverInternalDataResult>(
      hostname_, DnsQueryType::UNSPECIFIED, base::TimeTicks::Now(),
      base::Time::Now(), HostResolverInternalResult::Source::kUnknown,
      std::move(addresses), std::vector<std::string>{},
      std::vector<HostPortPair>{});
}

void HostResolverNat64Task::OnIOComplete(int result) {
  DCHECK_NE(result, ERR_IO_PENDING);
  auto endpoints = MakeResult(result);
  std::move(completion_callback_).Run(std::move(endpoints));
}

}  // namespace net
