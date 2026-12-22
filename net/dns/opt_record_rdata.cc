// Copyright 2022 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/opt_record_rdata.h"

#include <stddef.h>
#include <stdint.h>

#include <algorithm>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/check_is_test.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/feature_list.h"
#include "base/json/json_reader.h"
#include "base/memory/ptr_util.h"
#include "base/numerics/safe_conversions.h"
#include "base/strings/string_util.h"
#include "base/strings/string_view_util.h"
#include "base/values.h"
#include "net/base/features.h"
#include "net/dns/opt_record_parser.rs.h"
#include "net/dns/public/dns_protocol.h"

namespace net {

namespace {
std::vector<uint8_t> SerializeEdeOpt(uint16_t info_code,
                                     std::string_view extra_text) {
  std::vector<uint8_t> buf(sizeof(info_code) + extra_text.size());
  CHECK(opt_record_parser::write_ede(
      info_code, base::SpanToRustSlice(base::as_byte_span(extra_text)),
      rust::Slice<uint8_t>(buf)));
  return buf;
}

std::optional<std::string> GetFilteringDetailsString(
    const base::DictValue& dict,
    std::string_view key) {
  const std::string* val = dict.FindString(key);
  if (!val) {
    return std::nullopt;
  }
  if (!base::IsStringUTF8(*val)) {
    return std::nullopt;
  }
  return *val;
}

// Parses the Filtering Details (db and id from fdbs) from the EDE extra text.
std::vector<OptRecordRdata::EdeOpt::FilteringDetails> ParseFilteringDetails(
    std::string_view json) {
  std::optional<base::Value> value =
      base::JSONReader::Read(json, base::JSON_PARSE_RFC);
  if (!value || !value->is_dict()) {
    return {};
  }
  const base::DictValue& dict = value->GetDict();
  const base::ListValue* dbs = dict.FindList("fdbs");
  if (!dbs) {
    return {};
  }
  std::vector<OptRecordRdata::EdeOpt::FilteringDetails> filtering_details;
  for (const auto& fdb : *dbs) {
    if (!fdb.is_dict()) {
      continue;
    }
    const base::DictValue& entry = fdb.GetDict();
    auto db = GetFilteringDetailsString(entry, "db");
    auto id = GetFilteringDetailsString(entry, "id");
    if (db && id) {
      OptRecordRdata::EdeOpt::FilteringDetails meta;
      meta.database_operator_id = std::move(*db);
      meta.incident_id = std::move(*id);
      filtering_details.push_back(std::move(meta));
    }
  }
  return filtering_details;
}
}  // namespace

OptRecordRdata::Opt::~Opt() = default;

OptRecordRdata::Opt::Opt(base::span<const uint8_t> data)
    : data_(data.begin(), data.end()) {}

OptRecordRdata::Opt::Opt(std::vector<uint8_t> data) : data_(std::move(data)) {}

bool OptRecordRdata::Opt::operator==(const OptRecordRdata::Opt& other) const {
  return IsEqual(other);
}

bool OptRecordRdata::Opt::IsEqual(const OptRecordRdata::Opt& other) const {
  return GetCode() == other.GetCode() && data() == other.data();
}

OptRecordRdata::EdeOpt::EdeOpt(uint16_t info_code, std::string extra_text)
    : Opt(SerializeEdeOpt(info_code, extra_text)),
      info_code_(info_code),
      extra_text_(std::move(extra_text)) {}

OptRecordRdata::EdeOpt::EdeOpt(base::span<const uint8_t> data,
                               uint16_t info_code,
                               size_t extra_text_size)
    : Opt(data),
      info_code_(info_code),
      extra_text_(base::as_string_view(data.last(extra_text_size))) {
  if (base::FeatureList::IsEnabled(net::features::kUseStructuredDnsErrors)) {
    filtering_details_ = ParseFilteringDetails(extra_text_);
  }
}

OptRecordRdata::EdeOpt::FilteringDetails::FilteringDetails() = default;
OptRecordRdata::EdeOpt::FilteringDetails::~FilteringDetails() = default;
OptRecordRdata::EdeOpt::FilteringDetails::FilteringDetails(
    const FilteringDetails&) = default;
OptRecordRdata::EdeOpt::FilteringDetails&
OptRecordRdata::EdeOpt::FilteringDetails::operator=(const FilteringDetails&) =
    default;
OptRecordRdata::EdeOpt::FilteringDetails::FilteringDetails(
    FilteringDetails&&) noexcept = default;
OptRecordRdata::EdeOpt::FilteringDetails&
OptRecordRdata::EdeOpt::FilteringDetails::operator=(
    FilteringDetails&&) noexcept = default;

OptRecordRdata::EdeOpt::~EdeOpt() = default;

std::unique_ptr<OptRecordRdata::EdeOpt> OptRecordRdata::EdeOpt::Create(
    base::span<const uint8_t> data) {
  const auto parsed = opt_record_parser::parse_ede(base::SpanToRustSlice(data));
  if (!parsed.valid) {
    return nullptr;
  }
  return base::WrapUnique(
      new EdeOpt(data, parsed.info_code, parsed.extra_text_size));
}

std::unique_ptr<OptRecordRdata::EdeOpt>
OptRecordRdata::EdeOpt::CreateStructuredErrorsRequest() {
  return std::make_unique<EdeOpt>(EdeInfoCode::kOtherError, /*extra_text=*/"");
}

uint16_t OptRecordRdata::EdeOpt::GetCode() const {
  return EdeOpt::kOptCode;
}

OptRecordRdata::EdeOpt::EdeInfoCode
OptRecordRdata::EdeOpt::GetEnumFromInfoCode() const {
  return GetEnumFromInfoCode(info_code_);
}

OptRecordRdata::EdeOpt::EdeInfoCode OptRecordRdata::EdeOpt::GetEnumFromInfoCode(
    uint16_t info_code) {
  // Known enum values match the contiguous range of wire codes from zero.
  return static_cast<EdeInfoCode>(opt_record_parser::classify_ede_info_code(
      info_code, EdeInfoCode::kUnrecognizedErrorCode));
}

OptRecordRdata::PaddingOpt::PaddingOpt(base::span<const uint8_t> padding)
    : Opt(padding) {}

OptRecordRdata::PaddingOpt::PaddingOpt(uint16_t padding_len)
    : Opt(std::vector<uint8_t>(base::checked_cast<size_t>(padding_len))) {}

OptRecordRdata::PaddingOpt::~PaddingOpt() = default;

uint16_t OptRecordRdata::PaddingOpt::GetCode() const {
  return PaddingOpt::kOptCode;
}

OptRecordRdata::UnknownOpt::~UnknownOpt() = default;

std::unique_ptr<OptRecordRdata::UnknownOpt>
OptRecordRdata::UnknownOpt::CreateForTesting(uint16_t code,
                                             base::span<const uint8_t> data) {
  CHECK_IS_TEST();
  return base::WrapUnique(
      new OptRecordRdata::UnknownOpt(code, std::move(data)));
}

OptRecordRdata::UnknownOpt::UnknownOpt(uint16_t code,
                                       base::span<const uint8_t> data)
    : Opt(data), code_(code) {
  CHECK(!std::ranges::contains(kOptsWithDedicatedClasses, code));
}

uint16_t OptRecordRdata::UnknownOpt::GetCode() const {
  return code_;
}

OptRecordRdata::OptRecordRdata() = default;

OptRecordRdata::~OptRecordRdata() = default;

bool OptRecordRdata::operator==(const OptRecordRdata& other) const {
  return IsEqual(&other);
}

// static
std::unique_ptr<OptRecordRdata> OptRecordRdata::Create(
    base::span<const uint8_t> data) {
  const auto parsed = opt_record_parser::parse_options(
      base::SpanToRustSlice(data), EdeOpt::kOptCode);
  auto rdata = std::make_unique<OptRecordRdata>();
  rdata->buf_.assign(data.begin(), data.end());
  // Process the valid prefix before rejecting a malformed record so EDE
  // feature checks still occur in wire order.
  for (const auto& option : parsed.options) {
    const auto opt_data = data.subspan(option.data_offset, option.data_size);
    std::unique_ptr<Opt> opt;
    switch (option.code) {
      case PaddingOpt::kOptCode:
        opt = std::make_unique<PaddingOpt>(opt_data);
        break;
      case EdeOpt::kOptCode:
        opt = base::WrapUnique(
            new EdeOpt(opt_data, option.ede_info_code, option.ede_text_size));
        break;
      default:
        opt = base::WrapUnique(new UnknownOpt(option.code, opt_data));
        break;
    }
    rdata->opts_.emplace(option.code, std::move(opt));
  }

  if (!parsed.valid) {
    return nullptr;
  }
  return rdata;
}

uint16_t OptRecordRdata::Type() const {
  return OptRecordRdata::kType;
}

bool OptRecordRdata::IsEqual(const RecordRdata* other) const {
  if (other->Type() != Type()) {
    return false;
  }
  const OptRecordRdata* opt_other = static_cast<const OptRecordRdata*>(other);
  return opt_other->buf_ == buf_;
}

void OptRecordRdata::AddOpt(std::unique_ptr<Opt> opt) {
  base::span<const uint8_t> opt_data = opt->data();

  const size_t orig_rdata_size = buf_.size();
  buf_.resize(orig_rdata_size + Opt::kHeaderSize + opt_data.size());
  auto output = base::as_writable_byte_span(buf_).subspan(orig_rdata_size);
  const bool success = opt_record_parser::write_option(
      opt->GetCode(), base::SpanToRustSlice(opt_data),
      rust::Slice<uint8_t>(output.data(), output.size()));
  DCHECK(success);

  opts_.emplace(opt->GetCode(), std::move(opt));
}

bool OptRecordRdata::ContainsOptCode(uint16_t opt_code) const {
  return opts_.contains(opt_code);
}

std::vector<const OptRecordRdata::Opt*> OptRecordRdata::GetOpts() const {
  std::vector<const OptRecordRdata::Opt*> opts;
  opts.reserve(OptCount());
  for (const auto& elem : opts_) {
    opts.push_back(elem.second.get());
  }
  return opts;
}

std::vector<const OptRecordRdata::PaddingOpt*> OptRecordRdata::GetPaddingOpts()
    const {
  std::vector<const OptRecordRdata::PaddingOpt*> opts;
  auto range = opts_.equal_range(dns_protocol::kEdnsPadding);
  for (auto it = range.first; it != range.second; ++it) {
    opts.push_back(static_cast<const PaddingOpt*>(it->second.get()));
  }
  return opts;
}

std::vector<const OptRecordRdata::EdeOpt*> OptRecordRdata::GetEdeOpts() const {
  std::vector<const OptRecordRdata::EdeOpt*> opts;
  auto range = opts_.equal_range(dns_protocol::kEdnsExtendedDnsError);
  for (auto it = range.first; it != range.second; ++it) {
    opts.push_back(static_cast<const EdeOpt*>(it->second.get()));
  }
  return opts;
}

}  // namespace net
