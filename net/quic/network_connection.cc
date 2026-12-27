// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/quic/network_connection.h"

#include "base/logging.h"
#include "net/base/network_interfaces.h"
#include "net/quic/quic_session_connectivity.rs.h"

namespace net {

NetworkConnection::NetworkConnection()
    : state_(quic_session_connectivity::new_network_description()) {
  NetworkChangeNotifier::AddIPAddressObserver(this);
  NetworkChangeNotifier::AddConnectionTypeObserver(this);
  OnIPAddressChanged(NetworkChangeNotifier::IP_ADDRESS_CHANGE_NORMAL);
}

NetworkConnection::~NetworkConnection() {
  NetworkChangeNotifier::RemoveConnectionTypeObserver(this);
  NetworkChangeNotifier::RemoveIPAddressObserver(this);
}

NetworkChangeNotifier::ConnectionType NetworkConnection::connection_type() {
  return static_cast<NetworkChangeNotifier::ConnectionType>(
      state_->connection_type());
}

void NetworkConnection::OnIPAddressChanged(
    NetworkChangeNotifier::IPAddressChangeType change_type) {
  OnConnectionTypeChanged(NetworkChangeNotifier::GetConnectionType());
}

void NetworkConnection::OnConnectionTypeChanged(
    NetworkChangeNotifier::ConnectionType type) {
  DVLOG(1) << "Updating NetworkConnection's Cached Data";

  state_->update(type);
  connection_description_ =
      NetworkChangeNotifier::ConnectionTypeToString(type).c_str();
}

}  // namespace net
