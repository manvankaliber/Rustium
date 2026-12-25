// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/socks_client_socket.h"

#include <utility>

#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/logging.h"
#include "base/notreached.h"
#include "base/numerics/safe_conversions.h"
#include "net/base/address_list.h"
#include "net/base/io_buffer.h"
#include "net/base/network_handle.h"
#include "net/dns/public/dns_query_type.h"
#include "net/dns/public/secure_dns_policy.h"
#include "net/log/net_log_event_type.h"
#include "net/socket/socks_handshake.rs.h"
#include "net/traffic_annotation/network_traffic_annotation.h"

namespace net {

namespace {

int Socks4Error(const socks_handshake::FailureInfo& error) {
  using socks_handshake::Failure;
  switch (error.reason) {
    case Failure::Transport:
      return error.value;
    case Failure::Socks4Closed:
      return ERR_CONNECTION_CLOSED;
    case Failure::InvalidReply:
      DVLOG(1) << "Unknown response from SOCKS server.";
      break;
    case Failure::Rejected:
      DVLOG(1) << "SOCKS request rejected or failed";
      break;
    case Failure::HostUnreachable:
      DVLOG(1) << "SOCKS request failed because client is not running "
               << "identd (or not reachable from the server)";
      return ERR_SOCKS_CONNECTION_HOST_UNREACHABLE;
    case Failure::UserIdMismatch:
      DVLOG(1) << "SOCKS request failed because client's identd could "
               << "not confirm the user ID string in the request";
      break;
    case Failure::UnknownStatus:
      DVLOG(1) << "SOCKS server sent unknown response";
      break;
    default:
      NOTREACHED();
  }
  return ERR_SOCKS_CONNECTION_FAILED;
}

}  // namespace

SOCKSClientSocket::SOCKSClientSocket(
    std::unique_ptr<StreamSocket> transport_socket,
    const HostPortPair& destination,
    const NetworkAnonymizationKey& network_anonymization_key,
    RequestPriority priority,
    HostResolver* host_resolver,
    SecureDnsPolicy secure_dns_policy,
    const NetworkTrafficAnnotationTag& traffic_annotation)
    : transport_socket_(std::move(transport_socket)),
      host_resolver_(host_resolver),
      secure_dns_policy_(secure_dns_policy),
      destination_(destination),
      network_anonymization_key_(network_anonymization_key),
      priority_(priority),
      net_log_(transport_socket_->NetLog()),
      traffic_annotation_(traffic_annotation) {}

SOCKSClientSocket::~SOCKSClientSocket() {
  Disconnect();
}

int SOCKSClientSocket::Connect(CompletionOnceCallback callback) {
  DCHECK(transport_socket_);
  DCHECK(!handshake_);
  DCHECK(user_callback_.is_null());

  // If already connected, then just return OK.
  if (completed_handshake_) {
    return OK;
  }

  net_log_.BeginEvent(NetLogEventType::SOCKS_CONNECT);

  handshake_.emplace(socks_handshake::new_socks4());
  int rv = DriveHandshake();
  if (rv == ERR_IO_PENDING) {
    user_callback_ = std::move(callback);
  } else {
    ResetHandshake();
    net_log_.EndEventWithNetErrorCode(NetLogEventType::SOCKS_CONNECT, rv);
  }
  return rv;
}

void SOCKSClientSocket::Disconnect() {
  completed_handshake_ = false;
  resolve_host_request_.reset();
  transport_socket_->Disconnect();

  ResetHandshake();
  user_callback_.Reset();
}

bool SOCKSClientSocket::IsConnected() const {
  return completed_handshake_ && transport_socket_->IsConnected();
}

bool SOCKSClientSocket::IsConnectedAndIdle() const {
  return completed_handshake_ && transport_socket_->IsConnectedAndIdle();
}

const NetLogWithSource& SOCKSClientSocket::NetLog() const {
  return net_log_;
}

bool SOCKSClientSocket::WasEverUsed() const {
  return was_ever_used_;
}

NextProto SOCKSClientSocket::GetNegotiatedProtocol() const {
  if (transport_socket_) {
    return transport_socket_->GetNegotiatedProtocol();
  }
  NOTREACHED();
}

bool SOCKSClientSocket::GetSSLInfo(SSLInfo* ssl_info) {
  if (transport_socket_) {
    return transport_socket_->GetSSLInfo(ssl_info);
  }
  NOTREACHED();
}

int64_t SOCKSClientSocket::GetTotalReceivedBytes() const {
  return transport_socket_->GetTotalReceivedBytes();
}

void SOCKSClientSocket::ApplySocketTag(const SocketTag& tag) {
  return transport_socket_->ApplySocketTag(tag);
}

// Read is called by the transport layer above to read. This can only be done
// if the SOCKS handshake is complete.
int SOCKSClientSocket::Read(IOBuffer* buf,
                            int buf_len,
                            CompletionOnceCallback callback) {
  DCHECK(completed_handshake_);
  DCHECK(!handshake_);
  DCHECK(user_callback_.is_null());
  DCHECK(!callback.is_null());

  int rv = transport_socket_->Read(
      buf, buf_len,
      base::BindOnce(&SOCKSClientSocket::OnReadWriteComplete,
                     base::Unretained(this), std::move(callback)));
  if (rv > 0) {
    was_ever_used_ = true;
  }
  return rv;
}

int SOCKSClientSocket::ReadIfReady(IOBuffer* buf,
                                   int buf_len,
                                   CompletionOnceCallback callback) {
  DCHECK(completed_handshake_);
  DCHECK(!handshake_);
  DCHECK(user_callback_.is_null());
  DCHECK(!callback.is_null());

  // Pass |callback| directly instead of wrapping it with OnReadWriteComplete.
  // This is to avoid setting |was_ever_used_| unless data is actually read.
  int rv = transport_socket_->ReadIfReady(buf, buf_len, std::move(callback));
  if (rv > 0) {
    was_ever_used_ = true;
  }
  return rv;
}

int SOCKSClientSocket::CancelReadIfReady() {
  return transport_socket_->CancelReadIfReady();
}

// Write is called by the transport layer. This can only be done if the
// SOCKS handshake is complete.
int SOCKSClientSocket::Write(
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
      base::BindOnce(&SOCKSClientSocket::OnReadWriteComplete,
                     base::Unretained(this), std::move(callback)),
      traffic_annotation);
  if (rv > 0) {
    was_ever_used_ = true;
  }
  return rv;
}

int SOCKSClientSocket::SetReceiveBufferSize(int32_t size) {
  return transport_socket_->SetReceiveBufferSize(size);
}

int SOCKSClientSocket::SetSendBufferSize(int32_t size) {
  return transport_socket_->SetSendBufferSize(size);
}

void SOCKSClientSocket::DoCallback(int result) {
  DCHECK_NE(ERR_IO_PENDING, result);
  DCHECK(!user_callback_.is_null());

  // Since Run() may result in Read being called,
  // clear user_callback_ up front.
  DVLOG(1) << "Finished setting up SOCKS handshake";
  std::move(user_callback_).Run(result);
}

void SOCKSClientSocket::OnIOComplete(int result) {
  DCHECK(handshake_);
  CompleteHandshakeIO(result);
  int rv = DriveHandshake();
  if (rv != ERR_IO_PENDING) {
    ResetHandshake();
    net_log_.EndEventWithNetErrorCode(NetLogEventType::SOCKS_CONNECT, rv);
    DoCallback(rv);
  }
}

void SOCKSClientSocket::OnReadWriteComplete(CompletionOnceCallback callback,
                                            int result) {
  DCHECK_NE(ERR_IO_PENDING, result);
  DCHECK(!callback.is_null());

  if (result > 0) {
    was_ever_used_ = true;
  }
  std::move(callback).Run(result);
}

int SOCKSClientSocket::DriveHandshake() {
  using socks_handshake::Operation;
  for (;;) {
    int result;
    switch ((*handshake_)->operation()) {
      case Operation::Resolve:
        result = DoResolveHost();
        break;
      case Operation::Write:
        result = DoHandshakeIO(false);
        break;
      case Operation::Read:
        result = DoHandshakeIO(true);
        break;
      case Operation::Complete:
        completed_handshake_ = true;
        return OK;
      case Operation::Failed:
        return Socks4Error((*handshake_)->failure());
    }
    if (result == ERR_IO_PENDING) {
      return result;
    }
    CompleteHandshakeIO(result);
  }
}

void SOCKSClientSocket::CompleteHandshakeIO(int result) {
  using socks_handshake::Operation;
  const auto operation = (*handshake_)->operation();
  if (operation == Operation::Resolve) {
    CompleteResolveHost(result);
    return;
  }
  base::span<const uint8_t> input;
  if (operation == Operation::Read && result > 0) {
    CHECK_LE(static_cast<size_t>(result), (*handshake_)->read_size());
    input = handshake_buf_->first(result);
  }
  (*handshake_)->io_complete(result, base::SpanToRustSlice(input));
}

int SOCKSClientSocket::DoHandshakeIO(bool read) {
  const auto& handshake = **handshake_;
  const auto bytes =
      read ? rust::Slice<const uint8_t>() : handshake.write_bytes();
  const int size =
      base::checked_cast<int>(read ? handshake.read_size() : bytes.size());
  if (!handshake_buf_ || handshake_buf_->size() < size) {
    handshake_buf_ = base::MakeRefCounted<IOBufferWithSize>(size);
  }

  auto callback =
      base::BindOnce(&SOCKSClientSocket::OnIOComplete, base::Unretained(this));
  if (read) {
    return transport_socket_->Read(handshake_buf_.get(), size,
                                   std::move(callback));
  }
  // Keep the transport buffer independent of the Rust state on cancellation.
  handshake_buf_->first(size).copy_from(base::span<const uint8_t>(bytes));
  return transport_socket_->Write(handshake_buf_.get(), size,
                                  std::move(callback), traffic_annotation_);
}

void SOCKSClientSocket::ResetHandshake() {
  handshake_.reset();
  handshake_buf_.reset();
}

int SOCKSClientSocket::DoResolveHost() {
  // SOCKS4 only supports IPv4 addresses, so only try getting the IPv4
  // addresses for the target host.
  HostResolver::ResolveHostParameters parameters;
  parameters.dns_query_type = DnsQueryType::A;
  parameters.initial_priority = priority_;
  parameters.secure_dns_policy = secure_dns_policy_;
  resolve_host_request_ = host_resolver_->CreateRequest(
      destination_, network_anonymization_key_,
      // TODO(crbug.com/516746763): Support targeting a network for SOCKS
      // proxies.
      handles::kInvalidNetworkHandle, net_log_, parameters);

  return resolve_host_request_->Start(
      base::BindOnce(&SOCKSClientSocket::OnIOComplete, base::Unretained(this)));
}

void SOCKSClientSocket::CompleteResolveHost(int result) {
  resolve_error_info_ = resolve_host_request_->GetResolveErrorInfo();
  if (result != OK) {
    // SOCKS4 connects only after successful native resolution.
    (*handshake_)->resolved(result, {}, destination_.port());
    return;
  }

  DCHECK(!resolve_host_request_->GetAddressResults().empty());
  const IPEndPoint& endpoint =
      resolve_host_request_->GetAddressResults().front();

  // TODO(eroman): Try the remaining addresses if the first one fails.
  CHECK_EQ(ADDRESS_FAMILY_IPV4, endpoint.GetFamily());
  DVLOG(1) << "Resolved Host is : " << endpoint.ToStringWithoutPort();
  (*handshake_)
      ->resolved(result,
                 base::SpanToRustSlice(endpoint.address().bytes().span()),
                 destination_.port());
}

int SOCKSClientSocket::GetPeerAddress(IPEndPoint* address) const {
  return transport_socket_->GetPeerAddress(address);
}

int SOCKSClientSocket::GetLocalAddress(IPEndPoint* address) const {
  return transport_socket_->GetLocalAddress(address);
}

ResolveErrorInfo SOCKSClientSocket::GetResolveErrorInfo() const {
  return resolve_error_info_;
}

}  // namespace net
