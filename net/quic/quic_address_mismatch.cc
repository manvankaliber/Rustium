// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/quic/quic_address_mismatch.h"

#include "base/containers/span_rust.h"
#include "net/base/ip_address.h"
#include "net/quic/quic_packet_state.rs.h"

namespace net {

int GetAddressMismatch(const IPEndPoint& first_address,
                       const IPEndPoint& second_address) {
  return quic_packet_state::address_mismatch(
      base::SpanToRustSlice(base::span(first_address.address().bytes())),
      first_address.port(),
      base::SpanToRustSlice(base::span(second_address.address().bytes())),
      second_address.port(), QUIC_ADDRESS_MISMATCH_BASE,
      QUIC_PORT_MISMATCH_BASE, QUIC_ADDRESS_AND_PORT_MATCH_BASE);
}

}  // namespace net
