// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/websockets/websocket_handshake_stream_base.h"

#include <stddef.h>

#include <optional>
#include <utility>

#include "base/compiler_specific.h"
#include "base/containers/span_rust.h"
#include "base/metrics/histogram_functions.h"
#include "base/metrics/histogram_macros.h"
#include "net/http/http_request_headers.h"
#include "net/http/http_response_headers.h"
#include "net/websockets/websocket_handshake_constants.h"
#include "net/websockets/websocket_negotiation.rs.h"

namespace net {

namespace {

using HeaderValue = websocket_negotiation::HeaderValue;

rust::Slice<const uint8_t> Bytes(std::string_view value) {
  return base::SpanToRustSlice(base::as_byte_span(value));
}

std::string CopyBytes(const rust::Vec<uint8_t>& bytes) {
  if (bytes.empty()) {
    return {};
  }
  // SAFETY: CXX provides an initialized range owned by bytes for this copy.
  return UNSAFE_BUFFERS(
      std::string(reinterpret_cast<const char*>(bytes.data()), bytes.size()));
}

std::vector<HeaderValue> BorrowValues(const std::vector<std::string>& values) {
  std::vector<HeaderValue> result;
  result.reserve(values.size());
  for (const auto& value : values) {
    result.push_back({Bytes(value)});
  }
  return result;
}

std::vector<HeaderValue> EnumerateValues(const HttpResponseHeaders& headers,
                                         std::string_view name) {
  std::vector<HeaderValue> result;
  size_t iter = 0;
  while (std::optional<std::string_view> value =
             headers.EnumerateHeader(&iter, name)) {
    result.push_back({Bytes(*value)});
  }
  return result;
}

size_t AddVectorHeaderIfNonEmpty(std::string_view name,
                                 const std::vector<std::string>& values,
                                 HttpRequestHeaders* headers) {
  if (values.empty()) {
    return 0u;
  }
  const auto borrowed = BorrowValues(values);
  std::string joined = CopyBytes(websocket_negotiation::join_header_values(
      rust::Slice<const HeaderValue>(borrowed)));
  const size_t size = joined.size();
  headers->SetHeader(name, std::move(joined));
  return size;
}

}  // namespace

// static
std::string WebSocketHandshakeStreamBase::MultipleHeaderValuesMessage(
    std::string_view header_name) {
  return CopyBytes(websocket_negotiation::multiple_header_values_message(
      Bytes(header_name)));
}

// static
void WebSocketHandshakeStreamBase::AddVectorHeaders(
    const std::vector<std::string>& extensions,
    const std::vector<std::string>& protocols,
    HttpRequestHeaders* headers) {
  AddVectorHeaderIfNonEmpty(websockets::kSecWebSocketExtensions, extensions,
                            headers);
  const size_t protocol_header_size = AddVectorHeaderIfNonEmpty(
      websockets::kSecWebSocketProtocol, protocols, headers);
  base::UmaHistogramCounts10000("Net.WebSocket.ProtocolHeaderSize",
                                protocol_header_size);
}

// static
bool WebSocketHandshakeStreamBase::ValidateSubProtocol(
    const HttpResponseHeaders* headers,
    const std::vector<std::string>& requested_sub_protocols,
    std::string* sub_protocol,
    std::string* failure_message) {
  const auto received =
      EnumerateValues(*headers, websockets::kSecWebSocketProtocol);
  const auto requested = BorrowValues(requested_sub_protocols);
  const auto result = websocket_negotiation::validate_subprotocol(
      rust::Slice<const HeaderValue>(received),
      rust::Slice<const HeaderValue>(requested));
  if (!result.failure.empty()) {
    *failure_message = CopyBytes(result.failure);
    return false;
  }
  *sub_protocol = CopyBytes(result.value);
  return true;
}

// static
bool WebSocketHandshakeStreamBase::ValidateExtensions(
    const HttpResponseHeaders* headers,
    std::string* accepted_extensions_descriptor,
    std::string* failure_message,
    WebSocketExtensionParams* params) {
  const auto received =
      EnumerateValues(*headers, websockets::kSecWebSocketExtensions);
  const auto result = websocket_negotiation::validate_extensions(
      rust::Slice<const HeaderValue>(received));
  if (result.update_deflate) {
    params->deflate_parameters.ApplyRustState(result.deflate);
  }
  if (!result.header.failure.empty()) {
    *failure_message = CopyBytes(result.header.failure);
    return false;
  }
  *accepted_extensions_descriptor = CopyBytes(result.header.value);
  params->deflate_enabled = result.update_deflate;
  return true;
}

void WebSocketHandshakeStreamBase::RecordHandshakeResult(
    HandshakeResult result) {
  UMA_HISTOGRAM_ENUMERATION("Net.WebSocket.HandshakeResult2", result,
                            HandshakeResult::NUM_HANDSHAKE_RESULT_TYPES);
}

}  // namespace net
