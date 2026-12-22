// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/server/http_server_response_info.h"

#include <string_view>
#include <vector>

#include "base/check.h"
#include "base/compiler_specific.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "net/http/http_request_headers.h"
#include "net/server/server_request.rs.h"

namespace net {

namespace {

rust::Slice<const uint8_t> Bytes(std::string_view value) {
  return base::SpanToRustSlice(base::as_byte_span(value));
}

std::string_view View(const rust::Vec<uint8_t>& bytes) {
  // SAFETY: The Rust vector owns bytes.size() contiguous bytes.
  return UNSAFE_BUFFERS(std::string_view(
      reinterpret_cast<const char*>(bytes.data()), bytes.size()));
}

}  // namespace

HttpServerResponseInfo::HttpServerResponseInfo() : status_code_(HTTP_OK) {}

HttpServerResponseInfo::HttpServerResponseInfo(HttpStatusCode status_code)
    : status_code_(status_code) {}

HttpServerResponseInfo::HttpServerResponseInfo(
    const HttpServerResponseInfo& other) = default;

HttpServerResponseInfo::~HttpServerResponseInfo() = default;

// static
HttpServerResponseInfo HttpServerResponseInfo::CreateFor404() {
  HttpServerResponseInfo response(HTTP_NOT_FOUND);
  response.SetBody("", "text/html");
  return response;
}

// static
HttpServerResponseInfo HttpServerResponseInfo::CreateFor500(
    std::string_view body) {
  HttpServerResponseInfo response(HTTP_INTERNAL_SERVER_ERROR);
  response.SetBody(body, "text/html");
  return response;
}

void HttpServerResponseInfo::AddHeader(std::string_view name,
                                       std::string_view value) {
  headers_.emplace_back(name, value);
}

void HttpServerResponseInfo::SetBody(std::string_view body,
                                     std::string_view content_type) {
  DCHECK(body_.empty());
  body_ = body;
  SetContentHeaders(body.length(), content_type);
}

void HttpServerResponseInfo::SetContentHeaders(size_t content_length,
                                               std::string_view content_type) {
  const auto length = server_request::format_content_length(content_length);
  AddHeader(HttpRequestHeaders::kContentLength, View(length));
  AddHeader(HttpRequestHeaders::kContentType, content_type);
}

std::string HttpServerResponseInfo::Serialize() const {
  std::vector<server_request::ResponseHeader> headers;
  headers.reserve(headers_.size());
  for (const auto& [name, value] : headers_) {
    headers.push_back({Bytes(name), Bytes(value)});
  }
  const auto response = server_request::serialize_response(
      static_cast<int>(status_code_), Bytes(GetHttpReasonPhrase(status_code_)),
      rust::Slice<const server_request::ResponseHeader>(headers), Bytes(body_));
  return std::string(View(response));
}

HttpStatusCode HttpServerResponseInfo::status_code() const {
  return status_code_;
}

const std::string& HttpServerResponseInfo::body() const {
  return body_;
}

}  // namespace net
