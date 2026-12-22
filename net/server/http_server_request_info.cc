// Copyright 2011 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/server/http_server_request_info.h"

#include "base/check_op.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/strings/string_util.h"
#include "net/server/server_request.rs.h"

namespace net {

HttpServerRequestInfo::HttpServerRequestInfo() = default;

HttpServerRequestInfo::HttpServerRequestInfo(
    const HttpServerRequestInfo& other) = default;

HttpServerRequestInfo::~HttpServerRequestInfo() = default;

std::string HttpServerRequestInfo::GetHeaderValue(
    const std::string& header_name) const {
  DCHECK_EQ(base::ToLowerASCII(header_name), header_name);
  HttpServerRequestInfo::HeadersMap::const_iterator it =
      headers.find(header_name);
  if (it != headers.end()) {
    return it->second;
  }
  return std::string();
}

bool HttpServerRequestInfo::HasHeaderValue(
    const std::string& header_name,
    const std::string& header_value) const {
  DCHECK_EQ(base::ToLowerASCII(header_value), header_value);
  const std::string complete_value = GetHeaderValue(header_name);
  return server_request::has_header_value(
      base::SpanToRustSlice(base::as_byte_span(complete_value)),
      base::SpanToRustSlice(base::as_byte_span(header_value)));
}

}  // namespace net
