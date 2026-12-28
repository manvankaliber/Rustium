// Copyright 2020 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/https_record_rdata.h"

#include <stddef.h>
#include <stdint.h>

#include <memory>
#include <optional>
#include <string>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/containers/flat_set.h"
#include "base/containers/span.h"
#include "base/containers/span_reader.h"
#include "base/containers/span_rust.h"
#include "base/containers/to_vector.h"
#include "base/dcheck_is_on.h"
#include "base/strings/string_view_util.h"
#include "net/base/ip_address.h"
#include "net/dns/dns_names_util.h"
#include "net/dns/https_record_parser.rs.h"
#include "net/dns/public/dns_protocol.h"

namespace net {

namespace {

bool IsKnownParam(uint16_t key) {
  static_assert(dns_protocol::kHttpsServiceParamKeyMandatory == 0);
  static_assert(dns_protocol::kHttpsServiceParamKeyAlpn == 1);
  static_assert(dns_protocol::kHttpsServiceParamKeyNoDefaultAlpn == 2);
  static_assert(dns_protocol::kHttpsServiceParamKeyPort == 3);
  static_assert(dns_protocol::kHttpsServiceParamKeyIpv4Hint == 4);
  static_assert(dns_protocol::kHttpsServiceParamKeyEchConfig == 5);
  static_assert(dns_protocol::kHttpsServiceParamKeyIpv6Hint == 6);
  static_assert(dns_protocol::kHttpsServiceParamKeyTrustAnchorIDs == 13930);
  return https_record_parser::supported(key);
}

using https_record_parser::ByteRange;
using https_record_parser::RecordForm;

struct ParsedHttpsRecord {
  std::string target_name;
  base::span<const uint8_t> params;
  https_record_parser::ParsedRecord fields;
};

std::optional<ParsedHttpsRecord> ParseRecord(base::span<const uint8_t> data,
                                             RecordForm form) {
  auto reader = base::SpanReader(data);
  const auto priority_bytes = reader.Read<sizeof(uint16_t)>();
  if (!priority_bytes) {
    return std::nullopt;
  }
  auto target_name =
      dns_names_util::NetworkToDottedName(reader, true /* require_complete */);
  if (!target_name) {
    return std::nullopt;
  }

  const auto params = reader.remaining_span();
  auto fields =
      https_record_parser::parse_record(base::SpanToRustSlice(*priority_bytes),
                                        base::SpanToRustSlice(params), form);
  if (!fields.valid) {
    return std::nullopt;
  }
  return ParsedHttpsRecord{std::move(*target_name), params, std::move(fields)};
}

std::unique_ptr<ServiceFormHttpsRecordRdata> MakeServiceRecord(
    ParsedHttpsRecord record) {
  const auto bytes_at = [params = record.params](const ByteRange& range) {
    return params.subspan(range.offset, range.length);
  };
  const auto make_address = [&bytes_at](const ByteRange& range) {
    return IPAddress(bytes_at(range));
  };
  const auto& fields = record.fields;
  auto alpn_ids =
      base::ToVector(fields.alpn_ids, [&bytes_at](const ByteRange& range) {
        return std::string(base::as_string_view(bytes_at(range)));
      });
  auto trust_anchor_ids = base::ToVector(
      fields.trust_anchor_ids, [&bytes_at](const ByteRange& range) {
        return base::ToVector(bytes_at(range));
      });
  return std::make_unique<ServiceFormHttpsRecordRdata>(
      fields.priority, std::move(record.target_name),
      base::flat_set<uint16_t>(base::sorted_unique,
                               base::ToVector(fields.mandatory_keys)),
      std::move(alpn_ids), !fields.no_default_alpn,
      fields.has_port ? std::optional<uint16_t>(fields.port) : std::nullopt,
      base::ToVector(fields.ipv4_hint, make_address),
      bytes_at(fields.ech_config),
      base::ToVector(fields.ipv6_hint, make_address),
      std::move(trust_anchor_ids));
}

}  // namespace

// static
std::unique_ptr<HttpsRecordRdata> HttpsRecordRdata::Parse(
    base::span<const uint8_t> data) {
  if (!HasValidSize(data, kType)) {
    return nullptr;
  }

  auto record = ParseRecord(data, RecordForm::Either);
  if (!record) {
    return nullptr;
  }
  if (record->fields.priority == 0) {
    return std::make_unique<AliasFormHttpsRecordRdata>(
        std::move(record->target_name));
  }
  return MakeServiceRecord(std::move(*record));
}

HttpsRecordRdata::~HttpsRecordRdata() = default;

bool HttpsRecordRdata::IsEqual(const RecordRdata* other) const {
  DCHECK(other);

  if (other->Type() != kType) {
    return false;
  }

  const HttpsRecordRdata* https = static_cast<const HttpsRecordRdata*>(other);
  return IsEqual(https);
}

uint16_t HttpsRecordRdata::Type() const {
  return kType;
}

AliasFormHttpsRecordRdata* HttpsRecordRdata::AsAliasForm() {
  CHECK(IsAlias());
  return static_cast<AliasFormHttpsRecordRdata*>(this);
}

const AliasFormHttpsRecordRdata* HttpsRecordRdata::AsAliasForm() const {
  return const_cast<HttpsRecordRdata*>(this)->AsAliasForm();
}

ServiceFormHttpsRecordRdata* HttpsRecordRdata::AsServiceForm() {
  CHECK(!IsAlias());
  return static_cast<ServiceFormHttpsRecordRdata*>(this);
}

const ServiceFormHttpsRecordRdata* HttpsRecordRdata::AsServiceForm() const {
  return const_cast<HttpsRecordRdata*>(this)->AsServiceForm();
}

AliasFormHttpsRecordRdata::AliasFormHttpsRecordRdata(std::string alias_name)
    : alias_name_(std::move(alias_name)) {}

// static
std::unique_ptr<AliasFormHttpsRecordRdata> AliasFormHttpsRecordRdata::Parse(
    base::span<const uint8_t> data) {
  auto record = ParseRecord(data, RecordForm::Alias);
  if (!record) {
    return nullptr;
  }
  return std::make_unique<AliasFormHttpsRecordRdata>(
      std::move(record->target_name));
}

bool AliasFormHttpsRecordRdata::IsEqual(const HttpsRecordRdata* other) const {
  DCHECK(other);

  if (!other->IsAlias()) {
    return false;
  }

  const AliasFormHttpsRecordRdata* alias = other->AsAliasForm();
  return alias_name_ == alias->alias_name_;
}

bool AliasFormHttpsRecordRdata::IsAlias() const {
  return true;
}

ServiceFormHttpsRecordRdata::ServiceFormHttpsRecordRdata(
    HttpsRecordPriority priority,
    std::string service_name,
    base::flat_set<uint16_t> mandatory_keys,
    std::vector<std::string> alpn_ids,
    bool default_alpn,
    std::optional<uint16_t> port,
    std::vector<IPAddress> ipv4_hint,
    base::span<const uint8_t> ech_config,
    std::vector<IPAddress> ipv6_hint,
    std::vector<std::vector<uint8_t>> trust_anchor_ids)
    : priority_(priority),
      service_name_(std::move(service_name)),
      mandatory_keys_(std::move(mandatory_keys)),
      alpn_ids_(std::move(alpn_ids)),
      default_alpn_(default_alpn),
      port_(port),
      ipv4_hint_(std::move(ipv4_hint)),
      ech_config_(ech_config.begin(), ech_config.end()),
      ipv6_hint_(std::move(ipv6_hint)),
      trust_anchor_ids_(std::move(trust_anchor_ids)) {
  DCHECK_NE(priority_, 0);
  DCHECK(
      !mandatory_keys_.contains(dns_protocol::kHttpsServiceParamKeyMandatory));

#if DCHECK_IS_ON()
  for (const IPAddress& address : ipv4_hint_) {
    DCHECK(address.IsIPv4());
  }
  for (const IPAddress& address : ipv6_hint_) {
    DCHECK(address.IsIPv6());
  }
#endif  // DCHECK_IS_ON()
}

ServiceFormHttpsRecordRdata::~ServiceFormHttpsRecordRdata() = default;

bool ServiceFormHttpsRecordRdata::IsEqual(const HttpsRecordRdata* other) const {
  DCHECK(other);

  if (other->IsAlias()) {
    return false;
  }

  const ServiceFormHttpsRecordRdata* service = other->AsServiceForm();
  return priority_ == service->priority_ &&
         service_name_ == service->service_name_ &&
         mandatory_keys_ == service->mandatory_keys_ &&
         alpn_ids_ == service->alpn_ids_ &&
         default_alpn_ == service->default_alpn_ && port_ == service->port_ &&
         ipv4_hint_ == service->ipv4_hint_ &&
         ech_config_ == service->ech_config_ &&
         ipv6_hint_ == service->ipv6_hint_ &&
         trust_anchor_ids_ == service->trust_anchor_ids_;
}

bool ServiceFormHttpsRecordRdata::IsAlias() const {
  return false;
}

// static
std::unique_ptr<ServiceFormHttpsRecordRdata> ServiceFormHttpsRecordRdata::Parse(
    base::span<const uint8_t> data) {
  auto record = ParseRecord(data, RecordForm::Service);
  if (!record) {
    return nullptr;
  }
  return MakeServiceRecord(std::move(*record));
}

bool ServiceFormHttpsRecordRdata::IsCompatible() const {
  for (uint16_t mandatory_key : mandatory_keys_) {
    DCHECK_NE(mandatory_key, dns_protocol::kHttpsServiceParamKeyMandatory);
    if (!IsKnownParam(mandatory_key)) {
      return false;
    }
  }
  return true;
}

}  // namespace net
