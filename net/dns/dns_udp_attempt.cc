// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/dns_udp_attempt.h"

#include <stdint.h>

#include <memory>
#include <string>

#include "base/memory/scoped_refptr.h"
#include "base/time/time.h"
#include "base/values.h"
#include "net/base/completion_once_callback.h"
#include "net/base/io_buffer.h"
#include "net/base/ip_endpoint.h"
#include "net/base/net_errors.h"
#include "net/dns/dns_attempt.h"
#include "net/dns/dns_network_udp.rs.h"
#include "net/dns/dns_query.h"
#include "net/dns/dns_response.h"
#include "net/dns/dns_udp_tracker.h"
#include "net/dns/public/dns_protocol.h"
#include "net/log/net_log_capture_mode.h"
#include "net/log/net_log_values.h"
#include "net/log/net_log_with_source.h"
#include "net/socket/datagram_client_socket.h"
#include "net/traffic_annotation/network_traffic_annotation.h"

namespace net {

DnsUDPAttempt::DnsUDPAttempt(size_t server_index,
                             std::unique_ptr<DatagramClientSocket> socket,
                             const IPEndPoint& server,
                             std::unique_ptr<DnsQuery> query,
                             DnsUdpTracker* udp_tracker)
    : DnsAttempt(server_index),
      flow_(dns_udp_flow::new_flow()),
      socket_(std::move(socket)),
      server_(server),
      query_(std::move(query)),
      udp_tracker_(udp_tracker) {}

DnsUDPAttempt::~DnsUDPAttempt() = default;

int DnsUDPAttempt::Start(CompletionOnceCallback callback) {
  callback_ = std::move(callback);
  flow_->start(query_->io_buffer()->size());

  int rv = socket_->ConnectAsync(
      server_,
      base::BindOnce(&DnsUDPAttempt::OnIOComplete, base::Unretained(this)));
  if (rv == ERR_IO_PENDING) {
    return rv;
  }
  return DoLoop(rv);
}

const DnsQuery* DnsUDPAttempt::GetQuery() const {
  return query_.get();
}

const DnsResponse* DnsUDPAttempt::GetResponse() const {
  const DnsResponse* resp = response_.get();
  return (resp != nullptr && resp->IsValid()) ? resp : nullptr;
}

base::Value DnsUDPAttempt::GetRawResponseBufferForLog() const {
  if (!response_) {
    return base::Value();
  }
  return NetLogBinaryValue(response_->io_buffer()->data(), flow_->read_size());
}

const NetLogWithSource& DnsUDPAttempt::GetSocketNetLog() const {
  return socket_->NetLog();
}

bool DnsUDPAttempt::IsPending() const {
  return flow_->pending();
}

int DnsUDPAttempt::DoLoop(int result) {
  using dns_udp_flow::Action;
  for (;;) {
    const auto step = flow_->advance(result);
    switch (step.action) {
      case Action::Pending:
      case Action::Complete:
        return step.result;
      case Action::ConnectFailure:
        DVLOG(1) << "Failed to connect socket: " << result;
        udp_tracker_->RecordConnectionError(result);
        return step.result;
      case Action::Write:
        result =
            socket_->Write(query_->io_buffer(), query_->io_buffer()->size(),
                           base::BindOnce(&DnsUDPAttempt::OnIOComplete,
                                          base::Unretained(this)),
                           kTrafficAnnotation);
        break;
      case Action::Read:
        response_ = std::make_unique<DnsResponse>();
        result =
            socket_->Read(response_->io_buffer(), response_->io_buffer_size(),
                          base::BindOnce(&DnsUDPAttempt::OnIOComplete,
                                         base::Unretained(this)));
        break;
      case Action::Parse:
        return ParseResponse(step.result);
    }
  }
}

int DnsUDPAttempt::ParseResponse(int rv) {
  bool parse_result = response_->InitParse(rv, *query_);
  IPEndPoint local_address;
  if (socket_->GetLocalAddress(&local_address) == OK) {
    udp_tracker_->RecordQuery(local_address.port(), query_->id());
  }
  if (response_->id()) {
    udp_tracker_->RecordResponseId(query_->id(), response_->id().value());
  }

  const bool truncated =
      parse_result && (response_->flags() & dns_protocol::kFlagTC);
  const int rcode_error =
      parse_result && !truncated &&
              response_->rcode() != dns_protocol::kRcodeNOERROR
          ? FailureRcodeToNetError(response_->rcode())
          : OK;
  return dns_udp_flow::result(parse_result, truncated, rcode_error);
}

void DnsUDPAttempt::OnIOComplete(int rv) {
  rv = DoLoop(rv);
  if (rv != ERR_IO_PENDING) {
    std::move(callback_).Run(rv);
  }
}

}  // namespace net
