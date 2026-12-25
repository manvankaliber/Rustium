// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_proxy_client_socket.h"

#include <memory>
#include <utility>

#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "base/strings/string_util.h"
#include "base/types/expected.h"
#include "base/types/expected_macros.h"
#include "base/values.h"
#include "net/base/auth.h"
#include "net/base/completion_once_callback.h"
#include "net/base/host_port_pair.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/base/proxy_chain.h"
#include "net/base/proxy_delegate.h"
#include "net/http/http_basic_stream.h"
#include "net/http/http_log_util.h"
#include "net/http/http_network_session.h"
#include "net/http/http_request_headers.h"
#include "net/http/http_request_info.h"
#include "net/http/http_response_headers.h"
#include "net/http/http_stream_parser.h"
#include "net/http/proxy_tunnel.rs.h"
#include "net/log/net_log.h"
#include "net/log/net_log_event_type.h"
#include "net/socket/stream_socket.h"
#include "url/gurl.h"

namespace net {

using proxy_tunnel::Http1Step;

const int HttpProxyClientSocket::kDrainBodyBufferSize;

HttpProxyClientSocket::HttpProxyClientSocket(
    std::unique_ptr<StreamSocket> socket,
    const std::string& user_agent,
    const HostPortPair& endpoint,
    const ProxyChain& proxy_chain,
    size_t proxy_chain_index,
    scoped_refptr<HttpAuthController> http_auth_controller,
    ProxyDelegate* proxy_delegate,
    const NetworkTrafficAnnotationTag& traffic_annotation)
    : step_(Http1Step::Idle),
      user_agent_(user_agent),
      socket_(std::move(socket)),
      endpoint_(endpoint),
      auth_(std::move(http_auth_controller)),
      proxy_chain_(proxy_chain),
      proxy_chain_index_(proxy_chain_index),
      proxy_delegate_(proxy_delegate),
      traffic_annotation_(traffic_annotation),
      net_log_(socket_->NetLog()) {
  // Synthesize the bits of a request that are actually used.
  request_.url = GURL("https://" + endpoint.ToString());
  request_.method = "CONNECT";
}

HttpProxyClientSocket::~HttpProxyClientSocket() {
  Disconnect();
}

int HttpProxyClientSocket::RestartWithAuth(CompletionOnceCallback callback) {
  DCHECK_EQ(Http1Step::Idle, step_);
  DCHECK(user_callback_.is_null());

  int rv = PrepareForAuthRestart();
  if (rv != OK) {
    return rv;
  }

  rv = Drive();
  if (rv == ERR_IO_PENDING) {
    if (!callback.is_null()) {
      user_callback_ = std::move(callback);
    }
  }

  return rv;
}

const scoped_refptr<HttpAuthController>&
HttpProxyClientSocket::GetAuthController() const {
  return auth_;
}

const HttpResponseInfo* HttpProxyClientSocket::GetConnectResponseInfo() const {
  return response_.headers.get() ? &response_ : nullptr;
}

int HttpProxyClientSocket::Connect(CompletionOnceCallback callback) {
  DCHECK(socket_);
  DCHECK(user_callback_.is_null());

  if (step_ == Http1Step::Established) {
    return OK;
  }

  DCHECK_EQ(Http1Step::Idle, step_);
  step_ = Http1Step::GenerateToken;

  int rv = Drive();
  if (rv == ERR_IO_PENDING) {
    user_callback_ = std::move(callback);
  }
  return rv;
}

void HttpProxyClientSocket::Disconnect() {
  if (socket_) {
    socket_->Disconnect();
  }

  // Reset other states to make sure they aren't mistakenly used later.
  // These are the states initialized by Connect().
  step_ = Http1Step::Idle;
  user_callback_.Reset();
}

bool HttpProxyClientSocket::IsConnected() const {
  return step_ == Http1Step::Established && socket_->IsConnected();
}

bool HttpProxyClientSocket::IsConnectedAndIdle() const {
  return step_ == Http1Step::Established && socket_->IsConnectedAndIdle();
}

const NetLogWithSource& HttpProxyClientSocket::NetLog() const {
  return net_log_;
}

bool HttpProxyClientSocket::WasEverUsed() const {
  if (socket_) {
    return socket_->WasEverUsed();
  }
  NOTREACHED();
}

NextProto HttpProxyClientSocket::GetNegotiatedProtocol() const {
  // Do not delegate to `socket_`. While `socket_` may negotiate ALPN with the
  // proxy, this object represents the tunneled TCP connection to the origin.
  return NextProto::kProtoUnknown;
}

bool HttpProxyClientSocket::GetSSLInfo(SSLInfo* ssl_info) {
  // Do not delegate to `socket_`. While `socket_` may connect to the proxy with
  // TLS, this object represents the tunneled TCP connection to the origin.
  return false;
}

int64_t HttpProxyClientSocket::GetTotalReceivedBytes() const {
  return socket_->GetTotalReceivedBytes();
}

void HttpProxyClientSocket::ApplySocketTag(const SocketTag& tag) {
  return socket_->ApplySocketTag(tag);
}

int HttpProxyClientSocket::Read(IOBuffer* buf,
                                int buf_len,
                                CompletionOnceCallback callback) {
  DCHECK(user_callback_.is_null());
  if (!CheckDone()) {
    return ERR_TUNNEL_CONNECTION_FAILED;
  }

  return socket_->Read(buf, buf_len, std::move(callback));
}

int HttpProxyClientSocket::ReadIfReady(IOBuffer* buf,
                                       int buf_len,
                                       CompletionOnceCallback callback) {
  DCHECK(user_callback_.is_null());
  if (!CheckDone()) {
    return ERR_TUNNEL_CONNECTION_FAILED;
  }

  return socket_->ReadIfReady(buf, buf_len, std::move(callback));
}

int HttpProxyClientSocket::CancelReadIfReady() {
  return socket_->CancelReadIfReady();
}

int HttpProxyClientSocket::Write(
    IOBuffer* buf,
    int buf_len,
    CompletionOnceCallback callback,
    const NetworkTrafficAnnotationTag& traffic_annotation) {
  DCHECK_EQ(Http1Step::Established, step_);
  DCHECK(user_callback_.is_null());

  return socket_->Write(buf, buf_len, std::move(callback), traffic_annotation);
}

int HttpProxyClientSocket::SetReceiveBufferSize(int32_t size) {
  return socket_->SetReceiveBufferSize(size);
}

int HttpProxyClientSocket::SetSendBufferSize(int32_t size) {
  return socket_->SetSendBufferSize(size);
}

int HttpProxyClientSocket::GetPeerAddress(IPEndPoint* address) const {
  return socket_->GetPeerAddress(address);
}

int HttpProxyClientSocket::GetLocalAddress(IPEndPoint* address) const {
  return socket_->GetLocalAddress(address);
}

int HttpProxyClientSocket::PrepareForAuthRestart() {
  if (!response_.headers.get()) {
    return ERR_CONNECTION_RESET;
  }

  step_ = proxy_tunnel::http1_restart(
      response_.headers->IsKeepAlive(),
      http_stream_parser_->CanFindEndOfResponse(), socket_->IsConnected(),
      http_stream_parser_->IsResponseBodyComplete());
  return OK;
}

int HttpProxyClientSocket::ReuseSocketForAuth() {
  // Can't reuse the socket if there's still unread data on it.
  if (!socket_->IsConnectedAndIdle()) {
    return ERR_UNABLE_TO_REUSE_CONNECTION_FOR_PROXY_AUTH;
  }

  step_ = Http1Step::GenerateToken;
  is_reused_ = true;

  // Reset the other member variables.
  drain_buf_ = nullptr;
  parser_buf_ = nullptr;
  http_stream_parser_.reset();
  request_line_.clear();
  request_headers_.Clear();
  authorization_headers_.Clear();
  proxy_delegate_headers_.Clear();
  response_ = HttpResponseInfo();
  return OK;
}

void HttpProxyClientSocket::DoCallback(int result) {
  DCHECK_NE(ERR_IO_PENDING, result);
  DCHECK(!user_callback_.is_null());

  // Since Run() may result in Read being called,
  // clear user_callback_ up front.
  std::move(user_callback_).Run(result);
}

void HttpProxyClientSocket::OnIOComplete(int result) {
  DCHECK_NE(Http1Step::Idle, step_);
  DCHECK_NE(Http1Step::Established, step_);
  Complete(result);
  int rv = step_ == Http1Step::Idle ? result : Drive();
  if (rv != ERR_IO_PENDING) {
    DoCallback(rv);
  }
}

// C++ performs the requested operation and owns callbacks, buffers and NetLog.
// Keep the operation in step_ across ERR_IO_PENDING so both paths resume at
// exactly the same transition in Rust.
int HttpProxyClientSocket::Drive() {
  for (;;) {
    int rv = OK;
    switch (step_) {
      case Http1Step::GenerateToken:
        rv = DoGenerateAuthToken();
        break;
      case Http1Step::CalculateHeaders:
        rv = DoCalculateHeaders();
        break;
      case Http1Step::SendRequest:
        net_log_.BeginEvent(
            NetLogEventType::HTTP_TRANSACTION_TUNNEL_SEND_REQUEST);
        rv = DoSendRequest();
        break;
      case Http1Step::ReadHeaders:
        net_log_.BeginEvent(
            NetLogEventType::HTTP_TRANSACTION_TUNNEL_READ_HEADERS);
        rv = DoReadHeaders();
        break;
      case Http1Step::ProcessHeaders:
        rv = DoProcessResponseHeaders();
        break;
      case Http1Step::DrainBody:
        if (!drain_buf_) {
          drain_buf_ =
              base::MakeRefCounted<IOBufferWithSize>(kDrainBodyBufferSize);
        }
        rv = DoDrainBody();
        break;
      case Http1Step::ReuseSocket:
        step_ = Http1Step::Idle;
        rv = ReuseSocketForAuth();
        if (rv != OK) {
          return rv;
        }
        continue;
      case Http1Step::Disconnect:
        socket_->Disconnect();
        [[fallthrough]];
      case Http1Step::CannotReuse:
        step_ = Http1Step::Idle;
        return ERR_UNABLE_TO_REUSE_CONNECTION_FOR_PROXY_AUTH;
      case Http1Step::Challenge:
        step_ = Http1Step::Idle;
        SanitizeProxyAuth(response_);
        return HandleProxyAuthChallenge(auth_.get(), &response_, net_log_);
      case Http1Step::Reject:
        step_ = Http1Step::Idle;
        return ERR_TUNNEL_CONNECTION_FAILED;
      case Http1Step::Established:
        return OK;
      case Http1Step::Idle:
        NOTREACHED();
    }
    if (rv == ERR_IO_PENDING) {
      return rv;
    }
    Complete(rv);
    if (step_ == Http1Step::Idle) {
      return rv;
    }
  }
}

void HttpProxyClientSocket::Complete(int result) {
  DCHECK_NE(ERR_IO_PENDING, result);
  proxy_tunnel::Http1Input input{};
  if (step_ == Http1Step::GenerateToken) {
    input.request_ready = !request_line_.empty();
  } else if (step_ == Http1Step::ReadHeaders && result >= 0) {
    input.http_1_or_later =
        response_.headers->GetHttpVersion() >= HttpVersion(1, 0);
  } else if (step_ == Http1Step::ProcessHeaders && result == OK) {
    input.status = response_.headers->response_code();
    input.buffered = http_stream_parser_->IsMoreDataBuffered();
  } else if (step_ == Http1Step::DrainBody && result >= 0) {
    input.body_complete = http_stream_parser_->IsResponseBodyComplete();
  }
  const auto operation = step_;
  step_ = proxy_tunnel::http1_next(operation, result, input);
  if (operation == Http1Step::SendRequest) {
    net_log_.EndEventWithNetErrorCode(
        NetLogEventType::HTTP_TRANSACTION_TUNNEL_SEND_REQUEST,
        result < 0 ? result : OK);
  } else if (operation == Http1Step::ReadHeaders) {
    if (step_ == Http1Step::ProcessHeaders) {
      NetLogResponseHeaders(
          net_log_,
          NetLogEventType::HTTP_TRANSACTION_READ_TUNNEL_RESPONSE_HEADERS,
          response_.headers.get());
    }
    net_log_.EndEventWithNetErrorCode(
        NetLogEventType::HTTP_TRANSACTION_TUNNEL_READ_HEADERS,
        result < 0
            ? result
            : (step_ == Http1Step::Reject ? ERR_TUNNEL_CONNECTION_FAILED : OK));
  }
}

int HttpProxyClientSocket::DoGenerateAuthToken() {
  return auth_->MaybeGenerateAuthToken(
      &request_, response_.ssl_info,
      base::BindOnce(&HttpProxyClientSocket::OnIOComplete,
                     weak_factory_.GetWeakPtr()),
      net_log_);
}

int HttpProxyClientSocket::DoCalculateHeaders() {
  authorization_headers_.Clear();
  proxy_delegate_headers_.Clear();

  if (auth_->HaveAuth()) {
    auth_->AddAuthorizationHeader(&authorization_headers_);
  }

  if (proxy_delegate_) {
    ASSIGN_OR_RETURN(
        proxy_delegate_headers_,
        proxy_delegate_->OnBeforeTunnelRequest(
            proxy_chain_, proxy_chain_index_,
            base::BindOnce(
                &HttpProxyClientSocket::OnBeforeTunnelRequestComplete,
                weak_factory_.GetWeakPtr())),
        [](const auto& e) {
          // Success should always be reported via a base::expected containing
          // an HttpRequestHeaders, see ProxyDelegate::OnBeforeTunnelRequest.
          CHECK_NE(OK, e);
          return e;
        });
  }
  return OK;
}

void HttpProxyClientSocket::OnBeforeTunnelRequestComplete(
    base::expected<HttpRequestHeaders, Error> result) {
  if (result.has_value()) {
    proxy_delegate_headers_ = std::move(result.value());
    OnIOComplete(OK);
  } else {
    // OnBeforeTunnelRequestComplete should never report ERR_IO_PENDING since
    // it's used to signal that IO has completed.
    CHECK_NE(ERR_IO_PENDING, result.error());
    // Success should always be reported via a base::expected containing an
    // HttpRequestHeaders, see ProxyDelegate::OnBeforeTunnelRequest.
    CHECK_NE(OK, result.error());
    OnIOComplete(result.error());
  }
}

int HttpProxyClientSocket::DoSendRequest() {
  // This is constructed lazily (instead of within our Start method), so that
  // we have proxy info available.
  if (request_line_.empty()) {
    DCHECK(request_headers_.IsEmpty());

    HttpRequestHeaders extra_headers;
    extra_headers.MergeFrom(authorization_headers_);
    extra_headers.MergeFrom(proxy_delegate_headers_);

    BuildTunnelRequest(endpoint_, extra_headers, user_agent_, &request_line_,
                       &request_headers_);

    NetLogRequestHeaders(net_log_,
                         NetLogEventType::HTTP_TRANSACTION_SEND_TUNNEL_HEADERS,
                         request_line_, &request_headers_);
  }

  parser_buf_ = base::MakeRefCounted<GrowableIOBuffer>();
  http_stream_parser_ = std::make_unique<HttpStreamParser>(
      socket_.get(), is_reused_, request_.url, request_.method,
      /*upload_data_stream=*/nullptr, parser_buf_.get(), net_log_);
  return http_stream_parser_->SendRequest(
      request_line_, request_headers_, traffic_annotation_, &response_,
      base::BindOnce(&HttpProxyClientSocket::OnIOComplete,
                     base::Unretained(this)));
}

int HttpProxyClientSocket::DoReadHeaders() {
  return http_stream_parser_->ReadResponseHeaders(base::BindOnce(
      &HttpProxyClientSocket::OnIOComplete, base::Unretained(this)));
}

int HttpProxyClientSocket::DoProcessResponseHeaders() {
  if (proxy_delegate_) {
    return proxy_delegate_->OnTunnelHeadersReceived(
        proxy_chain_, proxy_chain_index_, *response_.headers,
        base::BindOnce(&HttpProxyClientSocket::OnIOComplete,
                       weak_factory_.GetWeakPtr()));
  }

  return OK;
}

int HttpProxyClientSocket::DoDrainBody() {
  DCHECK(drain_buf_.get());
  return http_stream_parser_->ReadResponseBody(
      drain_buf_.get(), kDrainBodyBufferSize,
      base::BindOnce(&HttpProxyClientSocket::OnIOComplete,
                     base::Unretained(this)));
}

bool HttpProxyClientSocket::CheckDone() {
  if (step_ != Http1Step::Established) {
    // We're trying to read the body of the response but we're still trying
    // to establish an SSL tunnel through the proxy.  We can't read these
    // bytes when establishing a tunnel because they might be controlled by
    // an active network attacker.  We don't worry about this for HTTP
    // because an active network attacker can already control HTTP sessions.
    // We reach this case when the user cancels a 407 proxy auth prompt.
    // See http://crbug.com/8473.
    DCHECK_EQ(407, response_.headers->response_code());

    return false;
  }
  return true;
}

//----------------------------------------------------------------

}  // namespace net
