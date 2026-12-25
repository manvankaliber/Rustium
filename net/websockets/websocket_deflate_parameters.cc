// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/websockets/websocket_deflate_parameters.h"

#include <vector>

#include "base/containers/span_rust.h"
#include "net/websockets/websocket_negotiation.rs.h"

namespace net {

WebSocketExtension WebSocketDeflateParameters::AsExtension() const {
  DCHECK(!server_max_window_bits_.is_specified ||
         server_max_window_bits_.has_value);
  const auto serialized =
      websocket_negotiation::serialize_deflate(ToRustState());
  WebSocketExtension extension(static_cast<std::string>(serialized.name));
  for (const auto& parameter : serialized.parameters) {
    auto name = static_cast<std::string>(parameter.name);
    extension.Add(parameter.value.empty()
                      ? WebSocketExtension::Parameter(name)
                      : WebSocketExtension::Parameter(
                            name, static_cast<std::string>(parameter.value)));
  }
  return extension;
}

bool WebSocketDeflateParameters::IsValidAsRequest(std::string*) const {
  if (server_max_window_bits_.is_specified) {
    DCHECK(server_max_window_bits_.has_value);
    DCHECK(IsValidWindowBits(server_max_window_bits_.bits));
  }
  if (client_max_window_bits_.is_specified &&
      client_max_window_bits_.has_value) {
    DCHECK(IsValidWindowBits(client_max_window_bits_.bits));
  }
  return true;
}

bool WebSocketDeflateParameters::IsValidAsResponse(
    std::string* failure_message) const {
  if (server_max_window_bits_.is_specified) {
    DCHECK(server_max_window_bits_.has_value);
    DCHECK(IsValidWindowBits(server_max_window_bits_.bits));
  }
  const auto error =
      websocket_negotiation::deflate_response_error(ToRustState());
  if (!error.empty()) {
    *failure_message = static_cast<std::string>(error);
    return false;
  }
  if (client_max_window_bits_.is_specified) {
    DCHECK(IsValidWindowBits(client_max_window_bits_.bits));
  }
  return true;
}

bool WebSocketDeflateParameters::Initialize(const WebSocketExtension& extension,
                                            std::string* failure_message) {
  std::vector<websocket_negotiation::Parameter> parameters;
  parameters.reserve(extension.parameters().size());
  for (const auto& parameter : extension.parameters()) {
    parameters.push_back({
        base::SpanToRustSlice(base::as_byte_span(parameter.name())),
        base::SpanToRustSlice(base::as_byte_span(parameter.value())),
    });
  }
  websocket_negotiation::DeflateState state;
  const auto error = websocket_negotiation::initialize_deflate(
      base::SpanToRustSlice(base::as_byte_span(extension.name())),
      rust::Slice<const websocket_negotiation::Parameter>(parameters), state);
  ApplyRustState(state);
  if (!error.empty()) {
    *failure_message = static_cast<std::string>(error);
    return false;
  }
  return true;
}

bool WebSocketDeflateParameters::IsCompatibleWith(
    const WebSocketDeflateParameters& response) const {
  DCHECK(IsValidAsRequest());
  DCHECK(response.IsValidAsResponse());
  return websocket_negotiation::compatible_deflate(ToRustState(),
                                                   response.ToRustState());
}

// static
bool WebSocketDeflateParameters::IsValidWindowBits(int bits) {
  return websocket_negotiation::is_valid_window_bits(bits);
}

websocket_negotiation::DeflateState WebSocketDeflateParameters::ToRustState()
    const {
  return {
      .server_no_context_takeover = server_context_take_over_mode_ ==
                                    WebSocketDeflater::DO_NOT_TAKE_OVER_CONTEXT,
      .client_no_context_takeover = client_context_take_over_mode_ ==
                                    WebSocketDeflater::DO_NOT_TAKE_OVER_CONTEXT,
      .server_window = {server_max_window_bits_.bits,
                        server_max_window_bits_.is_specified,
                        server_max_window_bits_.has_value},
      .client_window = {client_max_window_bits_.bits,
                        client_max_window_bits_.is_specified,
                        client_max_window_bits_.has_value},
  };
}

void WebSocketDeflateParameters::ApplyRustState(
    const websocket_negotiation::DeflateState& state) {
  server_context_take_over_mode_ =
      state.server_no_context_takeover
          ? WebSocketDeflater::DO_NOT_TAKE_OVER_CONTEXT
          : WebSocketDeflater::TAKE_OVER_CONTEXT;
  client_context_take_over_mode_ =
      state.client_no_context_takeover
          ? WebSocketDeflater::DO_NOT_TAKE_OVER_CONTEXT
          : WebSocketDeflater::TAKE_OVER_CONTEXT;
  server_max_window_bits_ = {state.server_window.bits,
                             state.server_window.specified,
                             state.server_window.has_value};
  client_max_window_bits_ = {state.client_window.bits,
                             state.client_window.specified,
                             state.client_window.has_value};
}

}  // namespace net
