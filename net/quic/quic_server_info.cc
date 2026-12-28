// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/quic/quic_server_info.h"

#include <limits>

#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/logging.h"
#include "base/pickle.h"
#include "base/stl_util.h"
#include "net/quic/quic_packet_state.rs.h"

using std::string;

namespace net {

QuicServerInfo::State::State() = default;

QuicServerInfo::State::~State() = default;

void QuicServerInfo::State::Clear() {
  base::STLClearObject(&server_config);
  base::STLClearObject(&source_address_token);
  base::STLClearObject(&cert_sct);
  base::STLClearObject(&chlo_hash);
  base::STLClearObject(&server_config_sig);
  base::STLClearObject(&certs);
}

QuicServerInfo::QuicServerInfo(const quic::QuicServerId& server_id)
    : server_id_(server_id) {}

QuicServerInfo::~QuicServerInfo() = default;

const QuicServerInfo::State& QuicServerInfo::state() const {
  return state_;
}

QuicServerInfo::State* QuicServerInfo::mutable_state() {
  return &state_;
}

bool QuicServerInfo::Parse(const string& data) {
  state_.Clear();
  if (data.empty()) {
    return false;
  }
  const auto parsed = quic_packet_state::parse_cache(
      base::SpanToRustSlice(base::as_byte_span(data)));
  static constexpr const char* kErrors[] = {"",
                                            "Missing version",
                                            "Unsupported version",
                                            "Malformed server_config",
                                            "Malformed source_address_token",
                                            "Malformed cert_sct",
                                            "Malformed chlo_hash",
                                            "Malformed server_config_sig",
                                            "Malformed num_certs",
                                            "Malformed cert"};
  if (parsed.error_field != 0) {
    DVLOG(1) << kErrors[parsed.error_field];
    return false;
  }

  auto copy = [](const rust::Vec<uint8_t>& bytes) {
    return bytes.empty() ? std::string()
                         : std::string(bytes.begin(), bytes.end());
  };
  state_.server_config = copy(parsed.fields[0].bytes);
  state_.source_address_token = copy(parsed.fields[1].bytes);
  state_.cert_sct = copy(parsed.fields[2].bytes);
  state_.chlo_hash = copy(parsed.fields[3].bytes);
  state_.server_config_sig = copy(parsed.fields[4].bytes);
  for (const auto& cert : parsed.certs) {
    state_.certs.push_back(copy(cert.bytes));
  }
  return true;
}

string QuicServerInfo::Serialize() {
  string pickled_data = SerializeInner();
  state_.Clear();
  return pickled_data;
}

string QuicServerInfo::SerializeInner() const {
  auto bytes = [](std::string_view value) {
    return base::SpanToRustSlice(base::as_byte_span(value));
  };
  const auto encoded = quic_packet_state::serialize_cache(
      bytes(state_.server_config), bytes(state_.source_address_token),
      bytes(state_.cert_sct), bytes(state_.chlo_hash),
      bytes(state_.server_config_sig), state_.certs);
  return encoded.empty() ? string() : string(encoded.begin(), encoded.end());
}

}  // namespace net
