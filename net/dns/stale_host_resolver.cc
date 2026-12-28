// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/stale_host_resolver.h"

#include <memory>
#include <optional>
#include <string>
#include <utility>
#include <vector>

#include "base/check_op.h"
#include "base/containers/flat_set.h"
#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "base/notimplemented.h"
#include "base/notreached.h"
#include "base/timer/timer.h"
#include "base/values.h"
#include "net/base/host_port_pair.h"
#include "net/base/net_errors.h"
#include "net/base/network_anonymization_key.h"
#include "net/base/network_handle.h"
#include "net/dns/context_host_resolver.h"
#include "net/dns/dns_network_stale.rs.h"
#include "net/dns/dns_util.h"
#include "net/dns/host_resolver.h"
#include "net/dns/public/host_resolver_results.h"
#include "net/dns/public/host_resolver_source.h"
#include "net/dns/public/resolve_error_info.h"
#include "net/log/net_log_with_source.h"
#include "url/scheme_host_port.h"

namespace net {

// A request made by the StaleHostResolver. May return fresh cached data,
// network data, or stale cached data.
class StaleHostResolver::RequestImpl : public HostResolver::ResolveHostRequest {
 public:
  // StaleOptions will be read directly from `resolver`.
  RequestImpl(base::WeakPtr<StaleHostResolver> resolver,
              const HostPortPair& host,
              const NetworkAnonymizationKey& network_anonymization_key,
              handles::NetworkHandle target_network,
              const NetLogWithSource& net_log,
              const ResolveHostParameters& input_parameters,
              const base::TickClock* tick_clock);
  ~RequestImpl() override = default;

  // HostResolver::ResolveHostRequest implementation:
  int Start(CompletionOnceCallback result_callback) override;
  const AddressList& GetAddressResults() const override;
  base::span<const HostResolverEndpointResult> GetEndpointResults()
      const override;
  base::span<const std::string> GetTextResults() const override;
  base::span<const HostPortPair> GetHostnameResults() const override;
  const base::flat_set<std::string>& GetDnsAliasResults() const override;
  ResolveErrorInfo GetResolveErrorInfo() const override;
  const std::optional<HostCache::EntryStaleness>& GetStaleInfo() const override;
  void ChangeRequestPriority(RequestPriority priority) override;
  std::optional<ResolutionDetails> GetResolutionDetails() const override;

  // Called on completion of an asynchronous (network) inner request. Expected
  // to be called by StaleHostResolver::OnNetworkRequestComplete().
  void OnNetworkRequestComplete(int error);

 private:
  bool have_network_request() const { return network_request_ != nullptr; }
  bool have_cache_data() const { return race_->has_cache(); }
  bool have_returned() const { return result_callback_.is_null(); }

  // Determines if the cache request represents a usable entry
  // per the requirements of `resolver_->options_`.
  bool CacheDataIsUsable() const;

  // Callback for `stale_timer_` that returns stale results.
  void OnStaleDelayElapsed();

  base::WeakPtr<StaleHostResolver> resolver_;

  const HostPortPair host_;
  const NetworkAnonymizationKey network_anonymization_key_;
  const handles::NetworkHandle target_network_;
  const NetLogWithSource net_log_;
  const ResolveHostParameters input_parameters_;

  // The callback passed into `Start()` to be called when the request returns.
  CompletionOnceCallback result_callback_;

  rust::Box<dns_stale_lookup::Race> race_;
  // Inner local-only/stale-allowed request.
  std::unique_ptr<ResolveHostRequest> cache_request_;
  // A timer that fires when the `Request` should return stale results, if the
  // underlying network request has not finished yet.
  base::OneShotTimer stale_timer_;

  // An inner request for network results. Only set if `cache_request_` gave a
  // stale or unusable result, and unset if the stale result is to be used as
  // the overall result.
  std::unique_ptr<ResolveHostRequest> network_request_;

  base::WeakPtrFactory<RequestImpl> weak_ptr_factory_{this};
};

StaleHostResolver::RequestImpl::RequestImpl(
    base::WeakPtr<StaleHostResolver> resolver,
    const HostPortPair& host,
    const NetworkAnonymizationKey& network_anonymization_key,
    handles::NetworkHandle target_network,
    const NetLogWithSource& net_log,
    const ResolveHostParameters& input_parameters,
    const base::TickClock* tick_clock)
    : resolver_(std::move(resolver)),
      host_(host),
      network_anonymization_key_(network_anonymization_key),
      target_network_(target_network),
      net_log_(net_log),
      input_parameters_(input_parameters),
      race_(dns_stale_lookup::new_race()),
      stale_timer_(tick_clock) {
  DCHECK(resolver_);
}

int StaleHostResolver::RequestImpl::Start(
    CompletionOnceCallback result_callback) {
  DCHECK(resolver_);
  DCHECK(!result_callback.is_null());

  HostResolver::ResolveHostParameters cache_parameters = input_parameters_;
  cache_parameters.cache_usage =
      HostResolver::ResolveHostParameters::CacheUsage::STALE_ALLOWED;
  cache_parameters.source = HostResolverSource::LOCAL_ONLY;
  cache_request_ = resolver_->inner_resolver_->CreateRequest(
      host_, network_anonymization_key_, target_network_, net_log_,
      cache_parameters);
  int error =
      cache_request_->Start(base::BindOnce([](int error) { NOTREACHED(); }));
  DCHECK_NE(ERR_IO_PENDING, error);
  const int cache_error = cache_request_->GetResolveErrorInfo().error;
  DCHECK_NE(ERR_IO_PENDING, cache_error);
  const auto& stale_info = cache_request_->GetStaleInfo();
  if (race_->cache_result(
          cache_error, stale_info && stale_info->is_stale(),
          input_parameters_.cache_usage ==
              HostResolver::ResolveHostParameters::CacheUsage::STALE_ALLOWED)) {
    return cache_error;
  }

  result_callback_ = std::move(result_callback);

  if (CacheDataIsUsable()) {
    // `stale_timer_` is deleted when the Request is deleted, so it's safe to
    // use Unretained here.
    stale_timer_.Start(
        FROM_HERE, resolver_->options_.delay,
        base::BindOnce(&StaleHostResolver::RequestImpl::OnStaleDelayElapsed,
                       base::Unretained(this)));
  } else {
    race_->discard_cache();
    cache_request_.reset();
  }

  // Don't check the cache again.
  HostResolver::ResolveHostParameters no_cache_parameters = input_parameters_;
  no_cache_parameters.cache_usage =
      HostResolver::ResolveHostParameters::CacheUsage::DISALLOWED;
  network_request_ = resolver_->inner_resolver_->CreateRequest(
      host_, network_anonymization_key_, target_network_, net_log_,
      no_cache_parameters);
  int network_rv = network_request_->Start(
      base::BindOnce(&StaleHostResolver::OnNetworkRequestComplete, resolver_,
                     network_request_.get(), weak_ptr_factory_.GetWeakPtr()));

  // Network resolver has returned synchronously (for example by resolving from
  // /etc/hosts).
  if (race_->network_returned(network_rv)) {
    stale_timer_.Stop();
  }
  return network_rv;
}

const AddressList& StaleHostResolver::RequestImpl::GetAddressResults() const {
  if (network_request_) {
    return network_request_->GetAddressResults();
  }

  DCHECK(cache_request_);
  return cache_request_->GetAddressResults();
}

base::span<const HostResolverEndpointResult>
StaleHostResolver::RequestImpl::GetEndpointResults() const {
  if (network_request_) {
    return network_request_->GetEndpointResults();
  }

  DCHECK(cache_request_);
  return cache_request_->GetEndpointResults();
}

base::span<const std::string> StaleHostResolver::RequestImpl::GetTextResults()
    const {
  if (network_request_) {
    return network_request_->GetTextResults();
  }

  DCHECK(cache_request_);
  return cache_request_->GetTextResults();
}

base::span<const HostPortPair>
StaleHostResolver::RequestImpl::GetHostnameResults() const {
  if (network_request_) {
    return network_request_->GetHostnameResults();
  }

  DCHECK(cache_request_);
  return cache_request_->GetHostnameResults();
}

const base::flat_set<std::string>&
StaleHostResolver::RequestImpl::GetDnsAliasResults() const {
  if (network_request_) {
    return network_request_->GetDnsAliasResults();
  }

  DCHECK(cache_request_);
  return cache_request_->GetDnsAliasResults();
}

ResolveErrorInfo StaleHostResolver::RequestImpl::GetResolveErrorInfo() const {
  if (network_request_) {
    return network_request_->GetResolveErrorInfo();
  }
  DCHECK(cache_request_);
  return cache_request_->GetResolveErrorInfo();
}

const std::optional<HostCache::EntryStaleness>&
StaleHostResolver::RequestImpl::GetStaleInfo() const {
  if (network_request_) {
    return network_request_->GetStaleInfo();
  }

  DCHECK(cache_request_);
  return cache_request_->GetStaleInfo();
}

void StaleHostResolver::RequestImpl::ChangeRequestPriority(
    RequestPriority priority) {
  if (network_request_) {
    network_request_->ChangeRequestPriority(priority);
  } else {
    DCHECK(cache_request_);
    cache_request_->ChangeRequestPriority(priority);
  }
}

std::optional<ResolutionDetails>
StaleHostResolver::RequestImpl::GetResolutionDetails() const {
  if (network_request_) {
    return network_request_->GetResolutionDetails();
  }
  if (cache_request_) {
    return cache_request_->GetResolutionDetails();
  }
  return std::nullopt;
}

void StaleHostResolver::RequestImpl::OnNetworkRequestComplete(int error) {
  DCHECK(resolver_);
  DCHECK(have_network_request());
  DCHECK(!have_returned());

  const auto completion = race_->network_finished(
      error, resolver_->options_.use_stale_on_name_not_resolved);
  stale_timer_.Stop();

  if (completion.winner == dns_stale_lookup::Winner::Cache) {
    network_request_.reset();
  } else {
    cache_request_.reset();
  }
  std::move(result_callback_).Run(completion.result);
}

bool StaleHostResolver::RequestImpl::CacheDataIsUsable() const {
  DCHECK(resolver_);
  DCHECK(cache_request_);

  if (cache_request_->GetResolveErrorInfo().error != OK) {
    return false;
  }
  DCHECK(cache_request_->GetStaleInfo());
  const auto& staleness = cache_request_->GetStaleInfo().value();
  const auto& options = resolver_->options_;
  return race_->allow_stale(staleness.expired_by.InMicroseconds(),
                            options.max_expired_time.InMicroseconds(),
                            staleness.stale_hits, options.max_stale_uses,
                            staleness.network_changes,
                            options.allow_other_network);
}

void StaleHostResolver::RequestImpl::OnStaleDelayElapsed() {
  DCHECK(!have_returned());
  DCHECK(have_cache_data());
  DCHECK(have_network_request());

  const auto completion = race_->timer_fired(!!resolver_);
  if (completion.winner == dns_stale_lookup::Winner::Cancelled) {
    network_request_.reset();
    return;
  }
  DCHECK(CacheDataIsUsable());

  // Let the late network result backfill the cache after notifying the user.
  resolver_->DetachRequest(std::move(network_request_));
  std::move(result_callback_).Run(completion.result);
}

// NOTE: Don't change these values without checking with all browsers using it.
// Currently this is being used but android_webview and Cronet.
StaleHostResolver::StaleOptions::StaleOptions()
    : max_expired_time(base::Hours(6)),
      allow_other_network(true),
      max_stale_uses(1),
      use_stale_on_name_not_resolved(true) {}

StaleHostResolver::StaleHostResolver(
    std::unique_ptr<ContextHostResolver> inner_resolver,
    const StaleOptions& stale_options)
    : inner_resolver_(std::move(inner_resolver)), options_(stale_options) {
  DCHECK_LE(0, stale_options.max_expired_time.InMicroseconds());
  DCHECK_LE(0, stale_options.max_stale_uses);
}

StaleHostResolver::~StaleHostResolver() = default;

void StaleHostResolver::OnShutdown() {
  inner_resolver_->OnShutdown();
}

std::unique_ptr<HostResolver::ResolveHostRequest>
StaleHostResolver::CreateRequest(
    url::SchemeHostPort host,
    NetworkAnonymizationKey network_anonymization_key,
    handles::NetworkHandle target_network,
    NetLogWithSource net_log,
    std::optional<ResolveHostParameters> optional_parameters) {
  // TODO(crbug.com/40181080): Propagate scheme.
  return CreateRequest(HostPortPair::FromSchemeHostPort(host),
                       network_anonymization_key, target_network, net_log,
                       optional_parameters);
}

std::unique_ptr<HostResolver::ResolveHostRequest>
StaleHostResolver::CreateRequest(
    const HostPortPair& host,
    const NetworkAnonymizationKey& network_anonymization_key,
    handles::NetworkHandle target_network,
    const NetLogWithSource& net_log,
    const std::optional<ResolveHostParameters>& optional_parameters) {
  DCHECK(tick_clock_);
  return std::make_unique<RequestImpl>(
      weak_ptr_factory_.GetWeakPtr(), host, network_anonymization_key,
      target_network, net_log,
      optional_parameters.value_or(ResolveHostParameters()), tick_clock_);
}

std::unique_ptr<HostResolver::ServiceEndpointRequest>
StaleHostResolver::CreateServiceEndpointRequest(
    Host host,
    NetworkAnonymizationKey network_anonymization_key,
    handles::NetworkHandle target_network,
    NetLogWithSource net_log,
    ResolveHostParameters parameters) {
  // TODO(crbug.com/335119455): Figure out a plan to support the
  // ServiceEndpointRequest API.
  NOTIMPLEMENTED();
  return nullptr;
}

HostCache* StaleHostResolver::GetHostCache() {
  return inner_resolver_->GetHostCache();
}

base::DictValue StaleHostResolver::GetDnsConfigAsValue() const {
  return inner_resolver_->GetDnsConfigAsValue();
}

std::unique_ptr<HostResolver::ProbeRequest>
StaleHostResolver::CreateDohProbeRequest() {
  return inner_resolver_->CreateDohProbeRequest();
}

void StaleHostResolver::SetRequestContext(URLRequestContext* request_context) {
  inner_resolver_->SetRequestContext(request_context);
}

bool StaleHostResolver::IsHappyEyeballsV3Enabled() const {
  return inner_resolver_->IsHappyEyeballsV3Enabled();
}

void StaleHostResolver::SetTickClockForTesting(
    const base::TickClock* tick_clock) {
  tick_clock_ = tick_clock;
  inner_resolver_->SetTickClockForTesting(tick_clock);
}

void StaleHostResolver::OnNetworkRequestComplete(
    ResolveHostRequest* network_request,
    base::WeakPtr<RequestImpl> stale_request,
    int error) {
  if (detached_requests_.erase(network_request)) {
    return;
  }

  // If not a detached request, there should still be an owning RequestImpl.
  // Otherwise the request should have been cancelled and this method never
  // called.
  DCHECK(stale_request);

  stale_request->OnNetworkRequestComplete(error);
}

void StaleHostResolver::DetachRequest(
    std::unique_ptr<ResolveHostRequest> request) {
  DCHECK_EQ(0u, detached_requests_.count(request.get()));
  detached_requests_[request.get()] = std::move(request);
}

}  // namespace net
