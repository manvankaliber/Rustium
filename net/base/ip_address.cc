// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/base/ip_address.h"

#include <stddef.h>

#include <array>
#include <optional>
#include <string_view>

#include "base/check_op.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/debug/alias.h"
#include "base/debug/crash_logging.h"
#include "base/logging.h"
#include "base/notreached.h"
#include "base/strings/string_split.h"
#include "base/strings/stringprintf.h"
#include "base/trace_event/memory_usage_estimator.h"
#include "base/values.h"
#include "net/base/ip_address_policy.rs.h"
#include "net/base/parse_number.h"
#include "url/gurl.h"
#include "url/url_canon_stdstring.h"

namespace net {
namespace {

::rust::Slice<uint8_t> WritableBytes(base::span<uint8_t> bytes) {
  return ::rust::Slice<uint8_t>(bytes.data(), bytes.size());
}

bool CreateIPMask(IPAddressBytes* address,
                  size_t prefix_length,
                  size_t address_size) {
  std::array<uint8_t, IPAddress::kIPv6AddressSize> bytes{};
  auto mask = base::span(bytes).first(address_size);
  if (!ip_address_policy::create_mask(prefix_length, WritableBytes(mask))) {
    return false;
  }
  address->Assign(mask);
  return true;
}

using RustDns64Prefix = ip_address_policy::Dns64Prefix;
static_assert(static_cast<Dns64PrefixLength>(RustDns64Prefix::Bits32) ==
              Dns64PrefixLength::k32bit);
static_assert(static_cast<Dns64PrefixLength>(RustDns64Prefix::Bits40) ==
              Dns64PrefixLength::k40bit);
static_assert(static_cast<Dns64PrefixLength>(RustDns64Prefix::Bits48) ==
              Dns64PrefixLength::k48bit);
static_assert(static_cast<Dns64PrefixLength>(RustDns64Prefix::Bits56) ==
              Dns64PrefixLength::k56bit);
static_assert(static_cast<Dns64PrefixLength>(RustDns64Prefix::Bits64) ==
              Dns64PrefixLength::k64bit);
static_assert(static_cast<Dns64PrefixLength>(RustDns64Prefix::Bits96) ==
              Dns64PrefixLength::k96bit);
static_assert(static_cast<Dns64PrefixLength>(RustDns64Prefix::Invalid) ==
              Dns64PrefixLength::kInvalid);

bool ParseCIDRBlockCheckPrefix(const IPAddress& ip_address,
                               std::string_view number_of_bits_literal,
                               size_t* prefix_length_in_bits) {
  // Parse the prefix length.
  uint32_t number_of_bits;
  if (!ParseUint32(number_of_bits_literal, ParseIntFormat::NON_NEGATIVE,
                   &number_of_bits)) {
    return false;
  }

  // Make sure the prefix length is in a valid range.
  if (number_of_bits > ip_address.size() * 8) {
    return false;
  }

  *prefix_length_in_bits = number_of_bits;
  return true;
}

}  // namespace

bool IPAddressBytes::operator<(const IPAddressBytes& other) const {
  return ip_address_policy::bytes_less(base::SpanToRustSlice(span()),
                                       base::SpanToRustSlice(other.span()));
}

bool IPAddressBytes::operator==(const IPAddressBytes& other) const {
  return ip_address_policy::bytes_equal(base::SpanToRustSlice(span()),
                                        base::SpanToRustSlice(other.span()));
}

void IPAddressBytes::Append(base::span<const uint8_t> data) {
  CHECK_LE(data.size(), static_cast<size_t>(16 - size_));
  size_ += data.size();
  base::span(*this).last(data.size()).copy_from(data);
}

size_t IPAddressBytes::EstimateMemoryUsage() const {
  return base::trace_event::EstimateMemoryUsage(bytes_);
}

// static
std::optional<IPAddress> IPAddress::FromValue(const base::Value& value) {
  if (!value.is_string()) {
    return std::nullopt;
  }

  return IPAddress::FromIPLiteral(value.GetString());
}

// static
std::optional<IPAddress> IPAddress::FromIPLiteral(std::string_view ip_literal) {
  IPAddress address;
  if (!address.AssignFromIPLiteral(ip_literal)) {
    return std::nullopt;
  }
  DCHECK(address.IsValid());
  return address;
}

bool IPAddress::IsPubliclyRoutable() const {
  return ip_address_policy::is_publicly_routable(
      base::SpanToRustSlice(ip_address_.span()));
}

bool IPAddress::IsMulticast() const {
  return ip_address_policy::is_multicast(
      base::SpanToRustSlice(ip_address_.span()));
}

bool IPAddress::IsZero() const {
  return ip_address_policy::is_zero(base::SpanToRustSlice(ip_address_.span()));
}

bool IPAddress::IsIPv4MappedIPv6() const {
  return ip_address_policy::is_ipv4_mapped_ipv6(
      base::SpanToRustSlice(ip_address_.span()));
}

bool IPAddress::IsLoopback() const {
  return ip_address_policy::is_loopback(
      base::SpanToRustSlice(ip_address_.span()));
}

bool IPAddress::IsLinkLocal() const {
  return ip_address_policy::is_link_local(
      base::SpanToRustSlice(ip_address_.span()));
}

bool IPAddress::IsUniqueLocalIPv6() const {
  return ip_address_policy::is_unique_local_ipv6(
      base::SpanToRustSlice(ip_address_.span()));
}

std::vector<uint8_t> IPAddress::CopyBytesToVector() const {
  return std::vector<uint8_t>(ip_address_.begin(), ip_address_.end());
}

// static
IPAddress IPAddress::IPv4Localhost() {
  static const uint8_t kLocalhostIPv4[] = {127, 0, 0, 1};
  return IPAddress(kLocalhostIPv4);
}

// static
IPAddress IPAddress::IPv6Localhost() {
  static const uint8_t kLocalhostIPv6[] = {0, 0, 0, 0, 0, 0, 0, 0,
                                           0, 0, 0, 0, 0, 0, 0, 1};
  return IPAddress(kLocalhostIPv6);
}

// static
IPAddress IPAddress::AllZeros(size_t num_zero_bytes) {
  CHECK_LE(num_zero_bytes, 16u);
  IPAddress result;
  result.ip_address_.Resize(num_zero_bytes);
  return result;
}

// static
IPAddress IPAddress::IPv4AllZeros() {
  return AllZeros(kIPv4AddressSize);
}

// static
IPAddress IPAddress::IPv6AllZeros() {
  return AllZeros(kIPv6AddressSize);
}

// static
bool IPAddress::CreateIPv4Mask(IPAddress* ip_address,
                               size_t mask_prefix_length) {
  return CreateIPMask(&(ip_address->ip_address_), mask_prefix_length,
                      kIPv4AddressSize);
}

// static
bool IPAddress::CreateIPv6Mask(IPAddress* ip_address,
                               size_t mask_prefix_length) {
  return CreateIPMask(&(ip_address->ip_address_), mask_prefix_length,
                      kIPv6AddressSize);
}

bool IPAddress::operator==(const IPAddress& that) const {
  return ip_address_ == that.ip_address_;
}

bool IPAddress::operator!=(const IPAddress& that) const {
  return ip_address_ != that.ip_address_;
}

bool IPAddress::operator<(const IPAddress& that) const {
  return ip_address_ < that.ip_address_;
}

std::string IPAddress::ToString() const {
  std::string str;
  url::StdStringCanonOutput output(&str);

  if (IsIPv4()) {
    url::AppendIPv4Address(ip_address_.span(), &output);
  } else if (IsIPv6()) {
    url::AppendIPv6Address(ip_address_.span(), &output);
  }

  output.Complete();
  return str;
}

base::Value IPAddress::ToValue() const {
  DCHECK(IsValid());
  return base::Value(ToString());
}

size_t IPAddress::EstimateMemoryUsage() const {
  return base::trace_event::EstimateMemoryUsage(ip_address_);
}

std::string IPAddressToStringWithPort(const IPAddress& address, uint16_t port) {
  std::string address_str = address.ToString();
  if (address_str.empty()) {
    return address_str;
  }

  if (address.IsIPv6()) {
    // Need to bracket IPv6 addresses since they contain colons.
    return base::StringPrintf("[%s]:%d", address_str.c_str(), port);
  }
  return base::StringPrintf("%s:%d", address_str.c_str(), port);
}

IPAddress ConvertIPv4ToIPv4MappedIPv6(const IPAddress& address) {
  CHECK(address.IsIPv4());
  std::array<uint8_t, IPAddress::kIPv6AddressSize> bytes{};
  ip_address_policy::map_ipv4(base::SpanToRustSlice(address.bytes().span()),
                              WritableBytes(bytes));
  return IPAddress(bytes);
}

IPAddress ConvertIPv4MappedIPv6ToIPv4(const IPAddress& address) {
  std::array<uint8_t, IPAddress::kIPv4AddressSize> bytes{};
  CHECK(ip_address_policy::unmap_ipv4(
      base::SpanToRustSlice(address.bytes().span()), WritableBytes(bytes)));
  return IPAddress(bytes);
}

bool IPAddressMatchesPrefix(const IPAddress& ip_address,
                            const IPAddress& ip_prefix,
                            size_t prefix_length_in_bits) {
  CHECK(ip_address.IsValid());
  CHECK(ip_prefix.IsValid());
  CHECK_LE(prefix_length_in_bits, ip_prefix.size() * 8);

  return ip_address_policy::matches_prefix(
      base::SpanToRustSlice(ip_address.bytes().span()),
      base::SpanToRustSlice(ip_prefix.bytes().span()), prefix_length_in_bits);
}

bool ParseCIDRBlock(std::string_view cidr_literal,
                    IPAddress* ip_address,
                    size_t* prefix_length_in_bits) {
  // We expect CIDR notation to match one of these two templates:
  //   <IPv4-literal> "/" <number of bits>
  //   <IPv6-literal> "/" <number of bits>
  std::vector<std::string_view> parts = base::SplitStringPiece(
      cidr_literal, "/", base::TRIM_WHITESPACE, base::SPLIT_WANT_ALL);
  if (parts.size() != 2) {
    return false;
  }

  // Parse the IP address.
  if (!ip_address->AssignFromIPLiteral(parts[0])) {
    return false;
  }

  return ParseCIDRBlockCheckPrefix(*ip_address, parts[1],
                                   prefix_length_in_bits);
}

std::optional<IPAddress> ParseCIDRBlockNonStandardURLFormat(
    std::string_view cidr_literal,
    size_t* prefix_length_in_bits) {
  // We expect CIDR notation to match one of these two templates:
  //   <IPv4-literal> "/" <number of bits>
  //   [<IPv6-literal>] "/" <number of bits>
  std::vector<std::string_view> parts = base::SplitStringPiece(
      cidr_literal, "/", base::TRIM_WHITESPACE, base::SPLIT_WANT_ALL);
  if (parts.size() != 2) {
    return std::nullopt;
  }

  IPAddress ip_address;
  if (!ParseURLHostnameToAddress(parts[0], &ip_address)) {
    return std::nullopt;
  }

  if (ParseCIDRBlockCheckPrefix(ip_address, parts[1], prefix_length_in_bits)) {
    return ip_address;
  } else {
    return std::nullopt;
  }
}

bool ParseURLHostnameToAddress(std::string_view hostname,
                               IPAddress* ip_address) {
  if (hostname.size() >= 2 && hostname.front() == '[' &&
      hostname.back() == ']') {
    // Strip the square brackets that surround IPv6 literals.
    auto ip_literal = std::string_view(hostname).substr(1, hostname.size() - 2);
    return ip_address->AssignFromIPLiteral(ip_literal) && ip_address->IsIPv6();
  }

  return ip_address->AssignFromIPLiteral(hostname) && ip_address->IsIPv4();
}

size_t CommonPrefixLength(const IPAddress& a1, const IPAddress& a2) {
  DCHECK_EQ(a1.size(), a2.size());
  return ip_address_policy::common_prefix_length(
      base::SpanToRustSlice(a1.bytes().span()),
      base::SpanToRustSlice(a2.bytes().span()));
}

size_t MaskPrefixLength(const IPAddress& mask) {
  return ip_address_policy::mask_prefix_length(
      base::SpanToRustSlice(mask.bytes().span()));
}

Dns64PrefixLength ExtractPref64FromIpv4onlyArpaAAAA(const IPAddress& address) {
  DCHECK(address.IsIPv6());
  return static_cast<Dns64PrefixLength>(ip_address_policy::extract_pref64(
      base::SpanToRustSlice(address.bytes().span())));
}

IPAddress ConvertIPv4ToIPv4EmbeddedIPv6(const IPAddress& ipv4_address,
                                        const IPAddress& ipv6_address,
                                        Dns64PrefixLength prefix_length) {
  DCHECK(ipv4_address.IsIPv4());
  DCHECK(ipv6_address.IsIPv6());
  std::array<uint8_t, IPAddress::kIPv6AddressSize> bytes{};
  const size_t size = ip_address_policy::embed_ipv4(
      base::SpanToRustSlice(ipv4_address.bytes().span()),
      base::SpanToRustSlice(ipv6_address.bytes().span()),
      static_cast<RustDns64Prefix>(prefix_length), WritableBytes(bytes));
  return size == 0 ? ipv4_address : IPAddress(base::span(bytes).first(size));
}

}  // namespace net
