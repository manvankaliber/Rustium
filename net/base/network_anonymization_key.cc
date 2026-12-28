// Copyright 2022 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
#include "net/base/network_anonymization_key.h"

#include <atomic>
#include <cstdint>
#include <optional>

#include "base/check.h"
#include "base/feature_list.h"
#include "base/no_destructor.h"
#include "base/notreached.h"
#include "base/numerics/safe_conversions.h"
#include "base/strings/strcat.h"
#include "base/types/pass_key.h"
#include "base/unguessable_token.h"
#include "base/values.h"
#include "net/base/features.h"
#include "net/base/net_export.h"
#include "net/base/network_isolation_key.h"
#include "net/base/network_isolation_partition.h"
#include "net/base/network_isolation_policy.rs.h"
#include "net/base/schemeful_site.h"
#include "net/cookies/site_for_cookies.h"

namespace net {

namespace {

using network_isolation_policy::AnonymizationLayout;
using network_isolation_policy::AnonymizationValue;

static_assert(static_cast<int32_t>(NetworkIsolationPartition::kGeneral) == 0);

// True if network state partitioning should be enabled regardless of feature
// settings.
bool g_partition_by_default = false;

// True if NAK::IsPartitioningEnabled has been called, and the value of
// `g_partition_by_default` cannot be changed.
constinit std::atomic<bool> g_partition_by_default_locked = false;

std::optional<NetworkIsolationPartition> ValueToNetworkIsolationPartition(
    const base::Value& value) {
  if (!value.is_int()) {
    return std::nullopt;
  }

  return NetworkIsolationPartitionFromInt(value.GetInt());
}

}  // namespace

NetworkAnonymizationKey::NetworkAnonymizationKey()
    : data_(Data::GetEmptyData()) {}

// static
NetworkAnonymizationKey NetworkAnonymizationKey::CreateEmptyWithPartition(
    NetworkIsolationPartition network_isolation_partition) {
  return NetworkAnonymizationKey(
      /*top_frame_site=*/std::nullopt, /*is_cross_site=*/false,
      /*nonce=*/std::nullopt, network_isolation_partition);
}

NetworkAnonymizationKey::NetworkAnonymizationKey(
    const NetworkAnonymizationKey& network_anonymization_key) = default;

NetworkAnonymizationKey::NetworkAnonymizationKey(
    NetworkAnonymizationKey&& network_anonymization_key) = default;

NetworkAnonymizationKey& NetworkAnonymizationKey::operator=(
    const NetworkAnonymizationKey& network_anonymization_key) = default;

NetworkAnonymizationKey& NetworkAnonymizationKey::operator=(
    NetworkAnonymizationKey&& network_anonymization_key) = default;

NetworkAnonymizationKey::NetworkAnonymizationKey(
    std::optional<SchemefulSite> top_frame_site,
    bool is_cross_site,
    std::optional<base::UnguessableToken> nonce,
    NetworkIsolationPartition network_isolation_partition)
    : data_(base::MakeRefCounted<Data>(std::move(top_frame_site),
                                       is_cross_site,
                                       std::move(nonce),
                                       network_isolation_partition)) {}

NetworkAnonymizationKey::~NetworkAnonymizationKey() = default;

NetworkAnonymizationKey NetworkAnonymizationKey::CreateFromFrameSite(
    const SchemefulSite& top_frame_site,
    const SchemefulSite& frame_site,
    std::optional<base::UnguessableToken> nonce,
    NetworkIsolationPartition network_isolation_partition) {
  bool is_cross_site = top_frame_site != frame_site;
  return NetworkAnonymizationKey(top_frame_site, is_cross_site, nonce,
                                 network_isolation_partition);
}

NetworkAnonymizationKey NetworkAnonymizationKey::CreateFromNetworkIsolationKey(
    const net::NetworkIsolationKey& network_isolation_key) {
  const auto& top = network_isolation_key.GetTopFrameSite();
  const auto& frame =
      network_isolation_key.GetFrameSiteForNetworkAnonymizationKey(
          base::PassKey<NetworkAnonymizationKey>());
  const bool is_cross_site = network_isolation_policy::project_cross_site(
      top.has_value(), frame.has_value(), top && frame && *top == *frame);
  return NetworkAnonymizationKey(
      top, is_cross_site, network_isolation_key.GetNonce(),
      network_isolation_key.GetNetworkIsolationPartition());
}

NetworkAnonymizationKey NetworkAnonymizationKey::CreateTransient() {
  SchemefulSite site_with_opaque_origin;
  return NetworkAnonymizationKey(std::move(site_with_opaque_origin),
                                 /*is_cross_site=*/false);
}

std::string NetworkAnonymizationKey::ToDebugString() const {
  std::string partition =
      network_isolation_partition() == NetworkIsolationPartition::kGeneral
          ? ""
          : base::StrCat({" (",
                          NetworkIsolationPartitionToDebugString(
                              network_isolation_partition()),
                          ")"});

  if (IsEmpty()) {
    return base::StrCat({"null", partition});
  }

  std::string top_frame_site = GetSiteDebugString(GetTopFrameSite());
  std::string_view is_cross_site = IsCrossSite() ? " cross_site" : " same_site";

  // Currently, if the NAK has a nonce it will be marked transient. For debug
  // purposes we will print the value but if called via
  // `NetworkAnonymizationKey::ToString` we will have already returned "".
  std::string nonce =
      GetNonce().has_value()
          ? base::StrCat({" (with nonce ", GetNonce()->ToString(), ")"})
          : "";

  return base::StrCat({top_frame_site, is_cross_site, nonce, partition});
}

bool NetworkAnonymizationKey::IsEmpty() const {
  return data_->is_empty();
}

bool NetworkAnonymizationKey::IsTransient() const {
  const auto& site = GetTopFrameSite();
  return network_isolation_policy::anonymization_key_is_transient(
      site.has_value(), site && site->opaque(), GetNonce().has_value());
}

bool NetworkAnonymizationKey::ToValue(base::Value* out_value) const {
  const auto& site = GetTopFrameSite();
  const auto layout = network_isolation_policy::anonymization_write_layout(
      site.has_value(), site && site->opaque(), GetNonce().has_value(),
      static_cast<int32_t>(network_isolation_partition()));
  switch (layout) {
    case AnonymizationLayout::kReject:
      return false;
    case AnonymizationLayout::kEmpty:
      *out_value = base::Value(base::ListValue());
      return true;
    case AnonymizationLayout::kEmptyWithPartition: {
      base::ListValue list;
      list.Append(base::strict_cast<int32_t>(network_isolation_partition()));
      *out_value = base::Value(std::move(list));
      return true;
    }
    case AnonymizationLayout::kSiteWithPartition:
      break;
    case AnonymizationLayout::kLegacySite:
      NOTREACHED();
  }

  std::optional<std::string> top_frame_value = SerializeSiteWithNonce(*site);
  if (!top_frame_value) {
    return false;
  }
  base::ListValue list;
  list.Append(std::move(top_frame_value).value());

  list.Append(IsCrossSite());

  list.Append(base::strict_cast<int32_t>(network_isolation_partition()));

  *out_value = base::Value(std::move(list));
  return true;
}

bool NetworkAnonymizationKey::FromValue(
    const base::Value& value,
    NetworkAnonymizationKey* network_anonymization_key) {
  if (!value.is_list()) {
    return false;
  }

  const base::ListValue& list = value.GetList();
  const auto size = list.size();
  const auto layout = network_isolation_policy::anonymization_read_layout(
      AnonymizationValue{size, size >= 2 && list[0].is_string(),
                         size >= 2 && list[1].is_bool()});
  if (layout == AnonymizationLayout::kReject) {
    return false;
  }
  if (layout == AnonymizationLayout::kEmpty) {
    *network_anonymization_key = NetworkAnonymizationKey();
    return true;
  }

  if (layout == AnonymizationLayout::kEmptyWithPartition) {
    std::optional<NetworkIsolationPartition> network_isolation_partition =
        ValueToNetworkIsolationPartition(list[0]);
    if (!network_isolation_partition) {
      return false;
    }
    *network_anonymization_key =
        NetworkAnonymizationKey::CreateEmptyWithPartition(
            *network_isolation_partition);
    return true;
  }

  // Check top_level_site is valid for any key scheme
  std::optional<SchemefulSite> top_frame_site =
      SchemefulSite::DeserializeWithNonce(
          base::PassKey<NetworkAnonymizationKey>(), list[0].GetString());
  if (!top_frame_site) {
    return false;
  }

  bool is_cross_site = list[1].GetBool();

  NetworkIsolationPartition network_isolation_partition =
      NetworkIsolationPartition::kGeneral;
  if (layout == AnonymizationLayout::kSiteWithPartition) {
    std::optional<NetworkIsolationPartition> parsed_partition =
        ValueToNetworkIsolationPartition(list[2]);
    if (!parsed_partition) {
      return false;
    }
    network_isolation_partition = *parsed_partition;
  }

  *network_anonymization_key = NetworkAnonymizationKey(
      std::move(top_frame_site), is_cross_site, /*nonce=*/std::nullopt,
      network_isolation_partition);
  return true;
}

std::string NetworkAnonymizationKey::GetSiteDebugString(
    const std::optional<SchemefulSite>& site) const {
  return site ? site->GetDebugString() : "null";
}

std::optional<std::string> NetworkAnonymizationKey::SerializeSiteWithNonce(
    const SchemefulSite& site) {
  return *(const_cast<SchemefulSite&>(site).SerializeWithNonce(
      base::PassKey<NetworkAnonymizationKey>()));
}

// static
bool NetworkAnonymizationKey::IsPartitioningEnabled() {
  g_partition_by_default_locked.store(true, std::memory_order_relaxed);
  return g_partition_by_default ||
         base::FeatureList::IsEnabled(
             features::kPartitionConnectionsByNetworkIsolationKey);
}

// static
void NetworkAnonymizationKey::PartitionByDefault() {
  DCHECK(!g_partition_by_default_locked.load(std::memory_order_relaxed));
  // Only set the global if none of the relevant features are overridden.
  if (!base::FeatureList::GetInstance()->IsFeatureOverridden(
          "PartitionConnectionsByNetworkIsolationKey")) {
    g_partition_by_default = true;
  }
}

// static
void NetworkAnonymizationKey::ClearGlobalsForTesting() {
  g_partition_by_default = false;
  g_partition_by_default_locked.store(false);
}

NET_EXPORT std::ostream& operator<<(std::ostream& os,
                                    const NetworkAnonymizationKey& nak) {
  os << nak.ToDebugString();
  return os;
}

// static
scoped_refptr<NetworkAnonymizationKey::Data>
NetworkAnonymizationKey::Data::GetEmptyData() {
  static base::NoDestructor<scoped_refptr<NetworkAnonymizationKey::Data>>
      empty_data(base::MakeRefCounted<Data>(base::PassKey<Data>()));
  return *empty_data;
}

NetworkAnonymizationKey::Data::Data(base::PassKey<Data>)
    : is_cross_site_(false),
      network_isolation_partition_(NetworkIsolationPartition::kGeneral) {
  CHECK(is_empty());
}

NetworkAnonymizationKey::Data::Data(
    std::optional<SchemefulSite> top_frame_site,
    bool is_cross_site,
    std::optional<base::UnguessableToken> nonce,
    NetworkIsolationPartition network_isolation_partition)
    : top_frame_site_(std::move(top_frame_site)),
      is_cross_site_(is_cross_site),
      nonce_(std::move(nonce)),
      network_isolation_partition_(network_isolation_partition) {}

NetworkAnonymizationKey::Data::~Data() = default;

}  // namespace net
