// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/socks5_client_socket.h"

#include <stddef.h>
#include <stdint.h>

#include <utility>

#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/notreached.h"
#include "base/numerics/safe_conversions.h"
#include "net/base/io_buffer.h"
#include "net/log/net_log_event_type.h"
#include "net/socket/socks_handshake.rs.h"
#include "net/traffic_annotation/network_traffic_annotation.h"

namespace net {

namespace {

using socks_handshake::Failure;
using socks_handshake::Operation;
using socks_handshake::Socks5Phase;

NetLogEventType EventForPhase(Socks5Phase phase) {
  switch (phase) {
    case Socks5Phase::GreetingWrite:
      return NetLogEventType::SOCKS5_GREET_WRITE;
    case Socks5Phase::GreetingRead:
      return NetLogEventType::SOCKS5_GREET_READ;
    case Socks5Phase::ConnectWrite:
      return NetLogEventType::SOCKS5_HANDSHAKE_WRITE;
    case Socks5Phase::ConnectRead:
      return NetLogEventType::SOCKS5_HANDSHAKE_READ;
  }
  NOTREACHED();
}

int LogSocks5Error(const NetLogWithSource& net_log,
                   const socks_handshake::FailureInfo& error) {
  switch (error.reason) {
    case Failure::Transport:
      return error.value;
    case Failure::HostnameTooBig:
      // The existing greeting event starts before hostname validation.
      net_log.BeginEvent(NetLogEventType::SOCKS5_GREET_WRITE);
      net_log.AddEvent(NetLogEventType::SOCKS_HOSTNAME_TOO_BIG);
      break;
    case Failure::GreetingClosed:
      net_log.AddEvent(
          NetLogEventType::SOCKS_UNEXPECTEDLY_CLOSED_DURING_GREETING);
      break;
    case Failure::ConnectClosed:
      net_log.AddEvent(
          NetLogEventType::SOCKS_UNEXPECTEDLY_CLOSED_DURING_HANDSHAKE);
      break;
    case Failure::UnexpectedVersion:
      net_log.AddEventWithIntParams(NetLogEventType::SOCKS_UNEXPECTED_VERSION,
                                    "version", error.value);
      break;
    case Failure::UnexpectedAuth:
      net_log.AddEventWithIntParams(NetLogEventType::SOCKS_UNEXPECTED_AUTH,
                                    "method", error.value);
      break;
    case Failure::ServerError:
      net_log.AddEventWithIntParams(NetLogEventType::SOCKS_SERVER_ERROR,
                                    "error_code", error.value);
      break;
    case Failure::UnknownAddressType:
      net_log.AddEventWithIntParams(NetLogEventType::SOCKS_UNKNOWN_ADDRESS_TYPE,
                                    "address_type", error.value);
      break;
    case Failure::InvalidReply:
      break;
    default:
      NOTREACHED();
  }
  return ERR_SOCKS_CONNECTION_FAILED;
}

}  // namespace

SOCKS5ClientSocket::SOCKS5ClientSocket(
    std::unique_ptr<StreamSocket> transport_socket,
    const HostPortPair& destination,
    const NetworkTrafficAnnotationTag& traffic_annotation)
    : transport_socket_(std::move(transport_socket)),
      destination_(destination),
      net_log_(transport_socket_->NetLog()),
      traffic_annotation_(traffic_annotation) {}

SOCKS5ClientSocket::~SOCKS5ClientSocket() {
  Disconnect();
}

int SOCKS5ClientSocket::Connect(CompletionOnceCallback callback) {
  DCHECK(transport_socket_);
  DCHECK(!handshake_);
  DCHECK(user_callback_.is_null());

  // If already connected, then just return OK.
  if (completed_handshake_) {
    return OK;
  }

  net_log_.BeginEvent(NetLogEventType::SOCKS5_CONNECT);

  handshake_.emplace(socks_handshake::new_socks5(
      base::SpanToRustSlice(base::as_byte_span(destination_.host())),
      destination_.port()));
  int rv = DriveHandshake();
  if (rv == ERR_IO_PENDING) {
    user_callback_ = std::move(callback);
  } else {
    ResetHandshake();
    net_log_.EndEventWithNetErrorCode(NetLogEventType::SOCKS5_CONNECT, rv);
  }
  return rv;
}

void SOCKS5ClientSocket::Disconnect() {
  completed_handshake_ = false;
  transport_socket_->Disconnect();

  ResetHandshake();
  user_callback_.Reset();
}

bool SOCKS5ClientSocket::IsConnected() const {
  return completed_handshake_ && transport_socket_->IsConnected();
}

bool SOCKS5ClientSocket::IsConnectedAndIdle() const {
  return completed_handshake_ && transport_socket_->IsConnectedAndIdle();
}

const NetLogWithSource& SOCKS5ClientSocket::NetLog() const {
  return net_log_;
}

bool SOCKS5ClientSocket::WasEverUsed() const {
  return was_ever_used_;
}

NextProto SOCKS5ClientSocket::GetNegotiatedProtocol() const {
  if (transport_socket_) {
    return transport_socket_->GetNegotiatedProtocol();
  }
  NOTREACHED();
}

bool SOCKS5ClientSocket::GetSSLInfo(SSLInfo* ssl_info) {
  if (transport_socket_) {
    return transport_socket_->GetSSLInfo(ssl_info);
  }
  NOTREACHED();
}

int64_t SOCKS5ClientSocket::GetTotalReceivedBytes() const {
  return transport_socket_->GetTotalReceivedBytes();
}

void SOCKS5ClientSocket::ApplySocketTag(const SocketTag& tag) {
  return transport_socket_->ApplySocketTag(tag);
}

// Read is called by the transport layer above to read. This can only be done
// if the SOCKS handshake is complete.
int SOCKS5ClientSocket::Read(IOBuffer* buf,
                             int buf_len,
                             CompletionOnceCallback callback) {
  DCHECK(completed_handshake_);
  DCHECK(!handshake_);
  DCHECK(user_callback_.is_null());
  DCHECK(!callback.is_null());

  int rv = transport_socket_->Read(
      buf, buf_len,
      base::BindOnce(&SOCKS5ClientSocket::OnReadWriteComplete,
                     base::Unretained(this), std::move(callback)));
  if (rv > 0) {
    was_ever_used_ = true;
  }
  return rv;
}

// Write is called by the transport layer. This can only be done if the
// SOCKS handshake is complete.
int SOCKS5ClientSocket::Write(
    IOBuffer* buf,
    int buf_len,
    CompletionOnceCallback callback,
    const NetworkTrafficAnnotationTag& traffic_annotation) {
  DCHECK(completed_handshake_);
  DCHECK(!handshake_);
  DCHECK(user_callback_.is_null());
  DCHECK(!callback.is_null());

  int rv = transport_socket_->Write(
      buf, buf_len,
      base::BindOnce(&SOCKS5ClientSocket::OnReadWriteComplete,
                     base::Unretained(this), std::move(callback)),
      traffic_annotation);
  if (rv > 0) {
    was_ever_used_ = true;
  }
  return rv;
}

int SOCKS5ClientSocket::SetReceiveBufferSize(int32_t size) {
  return transport_socket_->SetReceiveBufferSize(size);
}

int SOCKS5ClientSocket::SetSendBufferSize(int32_t size) {
  return transport_socket_->SetSendBufferSize(size);
}

void SOCKS5ClientSocket::DoCallback(int result) {
  DCHECK_NE(ERR_IO_PENDING, result);
  DCHECK(!user_callback_.is_null());

  // Since Run() may result in Read being called,
  // clear user_callback_ up front.
  std::move(user_callback_).Run(result);
}

void SOCKS5ClientSocket::OnIOComplete(int result) {
  DCHECK(handshake_);
  int rv = CompleteHandshakeIO(result);
  if (rv == OK) {
    rv = DriveHandshake();
  }
  if (rv != ERR_IO_PENDING) {
    ResetHandshake();
    net_log_.EndEvent(NetLogEventType::SOCKS5_CONNECT);
    DoCallback(rv);
  }
}

void SOCKS5ClientSocket::OnReadWriteComplete(CompletionOnceCallback callback,
                                             int result) {
  DCHECK_NE(ERR_IO_PENDING, result);
  DCHECK(!callback.is_null());

  if (result > 0) {
    was_ever_used_ = true;
  }
  std::move(callback).Run(result);
}

int SOCKS5ClientSocket::DriveHandshake() {
  for (;;) {
    const auto operation = (*handshake_)->operation();
    switch (operation) {
      case Operation::Complete:
        completed_handshake_ = true;
        return OK;
      case Operation::Failed:
        return LogSocks5Error(net_log_, (*handshake_)->failure());
      case Operation::Read:
      case Operation::Write:
        break;
      case Operation::Resolve:
        NOTREACHED();
    }

    net_log_.BeginEvent(EventForPhase((*handshake_)->socks5_phase()));
    int result = DoHandshakeIO(operation == Operation::Read);
    if (result == ERR_IO_PENDING) {
      return result;
    }
    result = CompleteHandshakeIO(result);
    if (result != OK) {
      return result;
    }
  }
}

int SOCKS5ClientSocket::CompleteHandshakeIO(int result) {
  auto& handshake = **handshake_;
  const auto event = EventForPhase(handshake.socks5_phase());
  base::span<const uint8_t> input;
  if (handshake.operation() == Operation::Read && result > 0) {
    CHECK_LE(static_cast<size_t>(result), handshake.read_size());
    input = handshake_buf_->first(result);
  }
  handshake.io_complete(result, base::SpanToRustSlice(input));
  const int rv = handshake.operation() == Operation::Failed
                     ? LogSocks5Error(net_log_, handshake.failure())
                     : OK;
  net_log_.EndEventWithNetErrorCode(event, rv);
  return rv;
}

int SOCKS5ClientSocket::DoHandshakeIO(bool read) {
  const auto& handshake = **handshake_;
  const auto bytes =
      read ? rust::Slice<const uint8_t>() : handshake.write_bytes();
  const int size =
      base::checked_cast<int>(read ? handshake.read_size() : bytes.size());
  if (!handshake_buf_ || handshake_buf_->size() < size) {
    handshake_buf_ = base::MakeRefCounted<IOBufferWithSize>(size);
  }

  auto callback =
      base::BindOnce(&SOCKS5ClientSocket::OnIOComplete, base::Unretained(this));
  if (read) {
    return transport_socket_->Read(handshake_buf_.get(), size,
                                   std::move(callback));
  }
  // Keep the transport buffer independent of the Rust state on cancellation.
  handshake_buf_->first(size).copy_from(base::span<const uint8_t>(bytes));
  return transport_socket_->Write(handshake_buf_.get(), size,
                                  std::move(callback), traffic_annotation_);
}

void SOCKS5ClientSocket::ResetHandshake() {
  handshake_.reset();
  handshake_buf_.reset();
}

int SOCKS5ClientSocket::GetPeerAddress(IPEndPoint* address) const {
  return transport_socket_->GetPeerAddress(address);
}

int SOCKS5ClientSocket::GetLocalAddress(IPEndPoint* address) const {
  return transport_socket_->GetLocalAddress(address);
}

}  // namespace net
