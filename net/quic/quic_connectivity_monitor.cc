// Copyright 2020 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/quic/quic_connectivity_monitor.h"

#include "base/metrics/histogram_functions.h"
#include "base/metrics/histogram_macros.h"
#include "base/numerics/safe_conversions.h"
#include "net/quic/quic_session_connectivity.rs.h"

namespace net {

QuicConnectivityMonitor::QuicConnectivityMonitor(
    handles::NetworkHandle default_network)
    : state_(quic_session_connectivity::new_monitor(default_network)) {}

QuicConnectivityMonitor::~QuicConnectivityMonitor() = default;

void QuicConnectivityMonitor::RecordConnectivityStatsToHistograms(
    const std::string& notification,
    handles::NetworkHandle affected_network) const {
  const auto stats =
      state_->stats(notification == "OnNetworkSoonToDisconnect" ||
                        notification == "OnNetworkDisconnected",
                    affected_network);
  if (!stats.collect) {
    return;
  }
  if (stats.has_speculative_count) {
    UMA_HISTOGRAM_COUNTS_100(
        "Net.QuicConnectivityMonitor.NumSessionsTrackedSinceSpeculativeError",
        stats.speculative_count);
  }
  UMA_HISTOGRAM_COUNTS_100(
      "Net.QuicConnectivityMonitor.NumActiveQuicSessionsAtNetworkChange",
      stats.active);
  UMA_HISTOGRAM_COUNTS_100(
      "Net.QuicConnectivityMonitor.NumAllSessionsDegradedAtNetworkChange",
      stats.all_degraded);
  base::UmaHistogramCustomCounts(
      "Net.QuicConnectivityMonitor.NumAllDegradedSessions." + notification,
      stats.all_degraded, 1, 100, 50);
  base::UmaHistogramPercentageObsoleteDoNotUse(
      "Net.QuicConnectivityMonitor.PercentageAllDegradedSessions." +
          notification,
      stats.all_percentage);
  if (stats.active >= 2u) {
    base::UmaHistogramCustomCounts(
        "Net.QuicConnectivityMonitor.NumActiveDegradingSessions." +
            notification,
        base::saturated_cast<int>(stats.degrading), 1, 100, 50);
    base::UmaHistogramPercentageObsoleteDoNotUse(
        "Net.QuicConnectivityMonitor.PercentageActiveDegradingSessions." +
            notification,
        stats.active_percentage);
  }
}

size_t QuicConnectivityMonitor::GetNumDegradingSessions() const {
  return state_->degrading_count();
}

size_t QuicConnectivityMonitor::GetCountForWriteErrorCode(int error) const {
  return state_->write_error_count(error);
}

void QuicConnectivityMonitor::SetInitialDefaultNetwork(
    handles::NetworkHandle network) {
  state_->set_initial(network);
}

void QuicConnectivityMonitor::OnSessionPathDegrading(
    QuicChromiumClientSession* session,
    handles::NetworkHandle network) {
  const auto event =
      state_->degrade(reinterpret_cast<uintptr_t>(session), network);
  if (event.record) {
    UMA_HISTOGRAM_COUNTS_100(
        "Net.QuicConnectivityMonitor.NumWriteErrorsSeenBeforeDegradation",
        event.sample);
  }
}

void QuicConnectivityMonitor::OnSessionResumedPostPathDegrading(
    QuicChromiumClientSession* session,
    handles::NetworkHandle network) {
  state_->resume(reinterpret_cast<uintptr_t>(session), network);
}

void QuicConnectivityMonitor::OnSessionEncounteringWriteError(
    QuicChromiumClientSession* session,
    handles::NetworkHandle network,
    int error) {
  const auto event =
      state_->write_error(reinterpret_cast<uintptr_t>(session), network, error);
  if (event.tracked) {
    UMA_HISTOGRAM_BOOLEAN(
        "Net.QuicConnectivityMonitor.SessionDegradedBeforeWriteError",
        event.record);
  }
}

void QuicConnectivityMonitor::OnSessionClosedAfterHandshake(
    QuicChromiumClientSession* session,
    handles::NetworkHandle network,
    quic::ConnectionCloseSource source,
    quic::QuicErrorCode error) {
  const bool record = source == quic::ConnectionCloseSource::FROM_PEER
                          ? error == quic::QUIC_PUBLIC_RESET
                          : error == quic::QUIC_PACKET_WRITE_ERROR ||
                                error == quic::QUIC_TOO_MANY_RTOS;
  state_->handshake_closed(network, record,
                           error == quic::QUIC_PACKET_WRITE_ERROR);
}

void QuicConnectivityMonitor::OnSessionRegistered(
    QuicChromiumClientSession* session,
    handles::NetworkHandle network) {
  state_->register_session(reinterpret_cast<uintptr_t>(session), network);
}

void QuicConnectivityMonitor::OnSessionRemoved(
    QuicChromiumClientSession* session) {
  state_->remove(reinterpret_cast<uintptr_t>(session));
}

void QuicConnectivityMonitor::OnDefaultNetworkUpdated(
    handles::NetworkHandle network) {
  state_->default_changed(network);
}

void QuicConnectivityMonitor::OnIPAddressChanged() {
  if (!NetworkChangeNotifier::AreNetworkHandlesSupported()) {
    state_->ip_changed(handles::kInvalidNetworkHandle);
  }
}

void QuicConnectivityMonitor::OnSessionGoingAwayOnIPAddressChange(
    QuicChromiumClientSession* session) {
  DCHECK_EQ(state_->degrading_count(), 0u);
  session->RemoveConnectivityObserver(this);
}

}  // namespace net
