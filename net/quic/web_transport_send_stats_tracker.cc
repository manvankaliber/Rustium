// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/quic/web_transport_send_stats_tracker.h"

#include <algorithm>
#include <cstdint>

#include "base/check.h"
#include "net/quic/quic_stream_state.rs.h"

namespace net {

WebTransportSendStatsTracker::WebTransportSendStatsTracker()
    : state_(quic_stream_state::new_send_stats()) {}
WebTransportSendStatsTracker::~WebTransportSendStatsTracker() = default;

void WebTransportSendStatsTracker::RegisterStream(
    quic::QuicStreamId id,
    quic::QuicStreamOffset application_data_offset) {
  CHECK(state_->add_stream(id, application_data_offset));
}

void WebTransportSendStatsTracker::RecordSent(quic::QuicStreamId id,
                                              quic::QuicStreamOffset offset,
                                              quic::QuicByteCount length) {
  state_->sent(id, offset, length);
}

void WebTransportSendStatsTracker::RecordAcknowledged(
    quic::QuicStreamId id,
    quic::QuicStreamOffset offset,
    quic::QuicByteCount length) {
  state_->acknowledged(id, offset, length);
}

void WebTransportSendStatsTracker::UnregisterStream(quic::QuicStreamId id) {
  state_->remove(id);
}

std::optional<WebTransportSendStreamStats>
WebTransportSendStatsTracker::GetStats(quic::QuicStreamId id) const {
  const auto stats = state_->get_stats(id);
  if (!stats.found) {
    return std::nullopt;
  }
  return WebTransportSendStreamStats{
      .bytes_sent = stats.sent,
      .bytes_acknowledged = stats.acknowledged,
  };
}

}  // namespace net
