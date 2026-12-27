// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/dns_tcp_attempt.h"

#include <stdint.h>

#include <memory>
#include <string>

#include "base/containers/span_rust.h"
#include "base/memory/scoped_refptr.h"
#include "base/notreached.h"
#include "base/time/time.h"
#include "base/values.h"
#include "net/base/completion_once_callback.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/dns/dns_attempt.h"
#include "net/dns/dns_network_tcp.rs.h"
#include "net/dns/dns_query.h"
#include "net/dns/dns_response.h"
#include "net/dns/public/dns_protocol.h"
#include "net/log/net_log_capture_mode.h"
#include "net/log/net_log_values.h"
#include "net/log/net_log_with_source.h"
#include "net/socket/stream_socket.h"
#include "net/traffic_annotation/network_traffic_annotation.h"

namespace net {

DnsTCPAttempt::DnsTCPAttempt(size_t server_index,
                             std::unique_ptr<StreamSocket> socket,
                             std::unique_ptr<DnsQuery> query)
    : DnsAttempt(server_index),
      flow_(dns_tcp_flow::new_flow()),
      socket_(std::move(socket)),
      query_(std::move(query)),
      length_buffer_(base::MakeRefCounted<IOBufferWithSize>(sizeof(uint16_t))) {
}

DnsTCPAttempt::~DnsTCPAttempt() = default;

int DnsTCPAttempt::Start(CompletionOnceCallback callback) {
  callback_ = std::move(callback);
  flow_->start(static_cast<size_t>(query_->io_buffer()->size()));
  int rv = socket_->Connect(
      base::BindOnce(&DnsTCPAttempt::OnIOComplete, base::Unretained(this)));
  if (rv == ERR_IO_PENDING) {
    return rv;
  }
  return DoLoop(rv);
}

const DnsQuery* DnsTCPAttempt::GetQuery() const {
  return query_.get();
}

const DnsResponse* DnsTCPAttempt::GetResponse() const {
  const DnsResponse* resp = response_.get();
  return (resp != nullptr && resp->IsValid()) ? resp : nullptr;
}

base::Value DnsTCPAttempt::GetRawResponseBufferForLog() const {
  if (!response_) {
    return base::Value();
  }

  return NetLogBinaryValue(response_->io_buffer()->data(),
                           response_->io_buffer_size());
}

const NetLogWithSource& DnsTCPAttempt::GetSocketNetLog() const {
  return socket_->NetLog();
}

bool DnsTCPAttempt::IsPending() const {
  return flow_->pending();
}

int DnsTCPAttempt::DoLoop(int result) {
  using dns_tcp_flow::Action;
  auto step = flow_->advance(result);
  for (;;) {
    scoped_refptr<IOBuffer> source;
    bool write = false;
    switch (step.action) {
      case Action::Pending:
        return ERR_IO_PENDING;
      case Action::Complete:
        return step.error;
      case Action::WriteLength:
        if (step.offset == 0) {
          const auto prefix = flow_->query_prefix();
          length_buffer_->span().copy_from(prefix);
        }
        source = length_buffer_;
        write = true;
        break;
      case Action::WriteQuery:
        source = query_->io_buffer();
        write = true;
        break;
      case Action::ReadLength:
        source = length_buffer_;
        break;
      case Action::DecodeLength:
        step = flow_->response_prefix(
            base::SpanToRustSlice(length_buffer_->span()));
        if (step.action == Action::ReadResponse) {
          response_ = std::make_unique<DnsResponse>(step.length);
        }
        continue;
      case Action::ReadResponse:
        source = response_->io_buffer();
        break;
      case Action::Parse: {
        const bool parsed = response_->InitParse(step.length, *query_);
        const bool truncated =
            parsed && (response_->flags() & dns_protocol::kFlagTC);
        const int rcode_error =
            parsed && !truncated &&
                    response_->rcode() != dns_protocol::kRcodeNOERROR
                ? FailureRcodeToNetError(response_->rcode())
                : OK;
        return dns_tcp_flow::response_result(parsed, truncated, rcode_error);
      }
    }
    CHECK(source);
    if (!buffer_ || step.offset == 0) {
      buffer_ = base::MakeRefCounted<DrainableIOBuffer>(source, source->size());
    }
    buffer_->SetOffset(static_cast<int>(step.offset));
    auto callback =
        base::BindOnce(&DnsTCPAttempt::OnIOComplete, base::Unretained(this));
    const int bytes = static_cast<int>(step.length);
    result = write ? socket_->Write(buffer_.get(), bytes, std::move(callback),
                                    kTrafficAnnotation)
                   : socket_->Read(buffer_.get(), bytes, std::move(callback));
    step = flow_->advance(result);
  }
}

void DnsTCPAttempt::OnIOComplete(int rv) {
  rv = DoLoop(rv);
  if (rv != ERR_IO_PENDING) {
    std::move(callback_).Run(rv);
  }
}

}  // namespace net
