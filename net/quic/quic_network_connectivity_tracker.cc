// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/quic/quic_network_connectivity_tracker.h"

#include "net/quic/quic_session_connectivity.rs.h"

namespace net {

QuicNetworkConnectivityTracker::QuicNetworkConnectivityTracker()
    : state_(quic_session_connectivity::new_network_history()) {
  NetworkChangeNotifier::AddIPAddressObserver(this);
}

QuicNetworkConnectivityTracker::~QuicNetworkConnectivityTracker() {
  NetworkChangeNotifier::RemoveIPAddressObserver(this);
}

void QuicNetworkConnectivityTracker::OnQuicWorkingOnCurrentNetwork() {
  state_->mark_working();
}

void QuicNetworkConnectivityTracker::ResetQuicWorkingOnCurrentNetwork() {
  state_->clear();
}

bool QuicNetworkConnectivityTracker::HasQuicEverWorkedOnCurrentNetwork() const {
  return state_->has_worked();
}

void QuicNetworkConnectivityTracker::OnIPAddressChanged(
    NetworkChangeNotifier::IPAddressChangeType change_type) {
  state_->clear();
}

}  // namespace net
