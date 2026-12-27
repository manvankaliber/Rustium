// Copyright 2025 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_stream_pool_ip_endpoint_state_tracker.h"

#include <optional>

#include "base/check.h"
#include "base/containers/span_rust.h"
#include "base/values.h"
#include "net/base/ip_endpoint.h"
#include "net/dns/host_resolver.h"
#include "net/dns/public/host_resolver_results.h"
#include "net/http/http_pool_endpoints.rs.h"
#include "net/http/http_stream_pool.h"

namespace net {
namespace {

stream_pool::Endpoint ViewOf(const IPEndPoint& endpoint) {
  return {.address = base::SpanToRustSlice(endpoint.address().bytes().span()),
          .port = endpoint.port(),
          .has_scope = endpoint.scope_id().has_value(),
          .scope = endpoint.scope_id().value_or(0)};
}

}  // namespace

HttpStreamPool::IPEndPointStateTracker::IPEndPointStateTracker(
    Delegate* delegate)
    : delegate_(delegate), history_(stream_pool::new_history()) {
  CHECK(delegate_);
}

HttpStreamPool::IPEndPointStateTracker::~IPEndPointStateTracker() = default;

std::optional<HttpStreamPool::IPEndPointStateTracker::IPEndPointState>
HttpStreamPool::IPEndPointStateTracker::GetState(
    const IPEndPoint& ip_endpoint) const {
  using stream_pool::EndpointState;
  static_assert(static_cast<EndpointState>(IPEndPointState::kFailed) ==
                EndpointState::Failed);
  static_assert(static_cast<EndpointState>(IPEndPointState::kSlowAttempting) ==
                EndpointState::SlowAttempting);
  static_assert(static_cast<EndpointState>(IPEndPointState::kSlowSucceeded) ==
                EndpointState::SlowSucceeded);
  auto state = history_->state_of(ViewOf(ip_endpoint));
  if (state == EndpointState::Fresh) {
    return std::nullopt;
  }
  return static_cast<IPEndPointState>(state);
}

void HttpStreamPool::IPEndPointStateTracker::OnEndpointSlow(
    const IPEndPoint& ip_endpoint) {
  history_->mark_slow(ViewOf(ip_endpoint));
}

void HttpStreamPool::IPEndPointStateTracker::OnEndpointSlowSucceeded(
    const IPEndPoint& ip_endpoint) {
  CHECK(history_->slow_success(ViewOf(ip_endpoint)));
}

void HttpStreamPool::IPEndPointStateTracker::OnEndpointFailed(
    const IPEndPoint& ip_endpoint) {
  history_->mark_failed(ViewOf(ip_endpoint));
}

void HttpStreamPool::IPEndPointStateTracker::RemoveSlowAttemptingEndpoint() {
  history_->forget_pending();
}

std::optional<IPEndPoint>
HttpStreamPool::IPEndPointStateTracker::GetIPEndPointToAttemptTcpBased() {
  auto* request = delegate_->GetServiceEndpointRequest();
  if (!request || request->GetEndpointResults().empty()) {
    return std::nullopt;
  }

  const bool svcb_optional = delegate_->IsSvcbOptional();
  std::optional<IPEndPoint> best;
  auto scan = history_->begin_scan();
  using stream_pool::Choice;
  for (bool v6 : {scan.prefer_ipv6, !scan.prefer_ipv6}) {
    for (const auto& service : request->GetEndpointResults()) {
      if (!delegate_->IsEndpointUsableForTcpBasedAttempt(service,
                                                         svcb_optional)) {
        continue;
      }
      for (const auto& endpoint :
           v6 ? service.ipv6_endpoints : service.ipv4_endpoints) {
        const auto choice = history_->consider(scan, ViewOf(endpoint));
        if (choice == Choice::Use) {
          return endpoint;
        }
        if (choice != Choice::Skip &&
            scan.accept_slow(
                choice, delegate_->HasEnoughTcpBasedAttemptsForSlowIPEndPoint(
                            endpoint))) {
          best = endpoint;
        }
      }
    }
  }
  return best;
}

base::ListValue HttpStreamPool::IPEndPointStateTracker::GetInfoAsValue() const {
  base::ListValue list;
  for (const auto& entry : history_->entries()) {
    const auto address =
        IPAddress(base::span(entry.address).first(entry.length));
    const IPEndPoint endpoint(
        address, entry.port,
        entry.has_scope ? std::optional(entry.scope) : std::nullopt);
    list.Append(base::DictValue()
                    .Set("ip_endpoint", endpoint.ToString())
                    .Set("state", static_cast<int>(entry.state)));
  }
  return list;
}

}  // namespace net
