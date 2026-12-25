// Copyright 2025 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_cache_util.h"

#include <optional>
#include <string_view>
#include <utility>

#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/notreached.h"
#include "net/base/load_flags.h"
#include "net/http/http_request_headers.h"
#include "net/http/http_response_headers.h"
#include "net/http/response_cache.rs.h"

namespace net::http_cache_util {

namespace {

rust::Slice<const uint8_t> HeaderBytes(std::string_view value) {
  return base::SpanToRustSlice(base::as_byte_span(value));
}

}  // namespace

int GetLoadFlagsForExtraHeaders(const HttpRequestHeaders& headers) {
  using Mode = response_cache::RequestCacheMode;
  switch (response_cache::request_cache_mode(
      headers.HasHeader("if-unmodified-since"), headers.HasHeader("if-match"),
      headers.HasHeader("if-range"),
      HeaderBytes(headers.GetHeaderView("cache-control").value_or("")),
      HeaderBytes(headers.GetHeaderView("pragma").value_or("")))) {
    case Mode::Disable:
      return LOAD_DISABLE_CACHE;
    case Mode::Bypass:
      return LOAD_BYPASS_CACHE;
    case Mode::Validate:
      return LOAD_VALIDATE_CACHE;
    case Mode::Normal:
      return LOAD_NORMAL;
  }
  NOTREACHED();
}

// static
base::expected<std::optional<ValidationHeaders>, std::string_view>
ValidationHeaders::MaybeCreate(const HttpRequestHeaders& extra_headers) {
  auto modified = extra_headers.GetHeaderView("if-modified-since");
  auto tag = extra_headers.GetHeaderView("if-none-match");
  if (!modified && !tag) {
    return std::nullopt;
  }
  if ((modified && modified->empty()) || (tag && tag->empty())) {
    return base::unexpected("Empty validation header value found");
  }
  return ValidationHeaders(
      {std::string(modified.value_or("")), std::string(tag.value_or(""))});
}

ValidationHeaders::ValidationHeaders(ValidationHeaderValues values)
    : values_(std::move(values)) {}

ValidationHeaders::~ValidationHeaders() = default;

ValidationHeaders::ValidationHeaders(ValidationHeaders&&) = default;
ValidationHeaders& ValidationHeaders::operator=(ValidationHeaders&&) = default;

bool ValidationHeaders::Match(
    const HttpResponseHeaders& response_headers) const {
  const auto modified =
      response_headers.EnumerateHeader(nullptr, "last-modified");
  const auto tag = response_headers.EnumerateHeader(nullptr, "etag");
  return response_cache::validators_match(
      HeaderBytes(values_[0]), HeaderBytes(values_[1]), modified.has_value(),
      HeaderBytes(modified.value_or("")), tag.has_value(),
      HeaderBytes(tag.value_or("")));
}

}  // namespace net::http_cache_util
