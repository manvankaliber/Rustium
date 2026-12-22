// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/server/http_server.h"

#include <string_view>
#include <utility>

#include "base/compiler_specific.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/location.h"
#include "base/logging.h"
#include "base/strings/string_view_util.h"
#include "base/task/single_thread_task_runner.h"
#include "net/base/net_errors.h"
#include "net/server/http_connection.h"
#include "net/server/http_server_request_info.h"
#include "net/server/http_server_response_info.h"
#include "net/server/server_request.rs.h"
#include "net/server/web_socket.h"
#include "net/server/web_socket_parse_result.h"
#include "net/socket/server_socket.h"
#include "net/socket/stream_socket.h"

namespace net {

namespace {

constexpr NetworkTrafficAnnotationTag
    kHttpServerErrorResponseTrafficAnnotation =
        DefineNetworkTrafficAnnotation("http_server_error_response",
                                       R"(
      semantics {
        sender: "HTTP Server"
        description: "Error response from the built-in HTTP server."
        trigger: "Sending a request to the HTTP server that it can't handle."
        data: "A 500 error code."
        destination: OTHER
        destination_other: "Any destination the consumer selects."
      }
      policy {
        cookies_allowed: NO
        setting:
          "This request cannot be disabled in settings. However it will never "
          "be made unless user activates an HTTP server."
        policy_exception_justification:
          "Not implemented, not used if HTTP Server is not activated."
      })");

std::string_view HeaderBytes(const rust::Vec<uint8_t>& bytes) {
  // SAFETY: The Rust vector owns bytes.size() contiguous bytes.
  return UNSAFE_BUFFERS(std::string_view(
      reinterpret_cast<const char*>(bytes.data()), bytes.size()));
}

void PopulateRequest(const server_request::ParsedRequest& parsed,
                     base::span<const uint8_t> data,
                     HttpServerRequestInfo& request) {
  if (parsed.method.present) {
    request.method = base::as_string_view(
        data.subspan(parsed.method.start, parsed.method.length));
  }
  if (parsed.path.present) {
    request.path = base::as_string_view(
        data.subspan(parsed.path.start, parsed.path.length));
  }
  for (const auto& header : parsed.headers) {
    auto [it, inserted] = request.headers.try_emplace(
        std::string(HeaderBytes(header.name)), HeaderBytes(header.value));
    if (!inserted) {
      // ParseHeaders also accepts an existing request with populated headers.
      const auto merged = server_request::join_header_values(
          base::SpanToRustSlice(base::as_byte_span(it->second)),
          rust::Slice<const uint8_t>(header.value));
      it->second = HeaderBytes(merged);
    }
  }
}

void LogUnsupportedProtocol(const server_request::ParsedRequest& parsed,
                            base::span<const uint8_t> data) {
  LOG(ERROR) << "Cannot handle request with protocol: "
             << base::as_string_view(data.subspan(parsed.protocol.start,
                                                  parsed.protocol.length));
}

}  // namespace

HttpServer::HttpServer(std::unique_ptr<ServerSocket> server_socket,
                       HttpServer::Delegate* delegate)
    : server_socket_(std::move(server_socket)), delegate_(delegate) {
  DCHECK(server_socket_);
  // Start accepting connections in next run loop in case when delegate is not
  // ready to get callbacks.
  base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE, base::BindOnce(&HttpServer::DoAcceptLoop,
                                weak_ptr_factory_.GetWeakPtr()));
}

HttpServer::~HttpServer() = default;

void HttpServer::AcceptWebSocket(
    int connection_id,
    const HttpServerRequestInfo& request,
    NetworkTrafficAnnotationTag traffic_annotation) {
  HttpConnection* connection = FindConnection(connection_id);
  if (connection == nullptr) {
    return;
  }
  DCHECK(connection->web_socket());
  connection->web_socket()->Accept(request, traffic_annotation);
}

void HttpServer::SendOverWebSocket(
    int connection_id,
    std::string_view data,
    NetworkTrafficAnnotationTag traffic_annotation) {
  HttpConnection* connection = FindConnection(connection_id);
  if (connection == nullptr) {
    return;
  }
  DCHECK(connection->web_socket());
  connection->web_socket()->Send(
      data, WebSocketFrameHeader::OpCodeEnum::kOpCodeText, traffic_annotation);
}

void HttpServer::SendRaw(int connection_id,
                         std::string_view data,
                         NetworkTrafficAnnotationTag traffic_annotation) {
  HttpConnection* connection = FindConnection(connection_id);
  if (connection == nullptr) {
    return;
  }

  bool writing_in_progress = !connection->write_buf()->IsEmpty();
  if (connection->write_buf()->Append(data) && !writing_in_progress) {
    DoWriteLoop(connection, traffic_annotation);
  }
}

void HttpServer::SendResponse(int connection_id,
                              const HttpServerResponseInfo& response,
                              NetworkTrafficAnnotationTag traffic_annotation) {
  SendRaw(connection_id, response.Serialize(), traffic_annotation);
}

void HttpServer::Send(int connection_id,
                      HttpStatusCode status_code,
                      std::string_view data,
                      std::string_view content_type,
                      NetworkTrafficAnnotationTag traffic_annotation) {
  HttpServerResponseInfo response(status_code);
  response.SetContentHeaders(data.size(), content_type);
  SendResponse(connection_id, response, traffic_annotation);
  SendRaw(connection_id, data, traffic_annotation);
}

void HttpServer::Send200(int connection_id,
                         std::string_view data,
                         std::string_view content_type,
                         NetworkTrafficAnnotationTag traffic_annotation) {
  Send(connection_id, HTTP_OK, data, content_type, traffic_annotation);
}

void HttpServer::Send404(int connection_id,
                         NetworkTrafficAnnotationTag traffic_annotation) {
  SendResponse(connection_id, HttpServerResponseInfo::CreateFor404(),
               traffic_annotation);
}

void HttpServer::Send500(int connection_id,
                         std::string_view message,
                         NetworkTrafficAnnotationTag traffic_annotation) {
  SendResponse(connection_id, HttpServerResponseInfo::CreateFor500(message),
               traffic_annotation);
}

void HttpServer::Close(int connection_id) {
  auto it = id_to_connection_.find(connection_id);
  if (it == id_to_connection_.end()) {
    return;
  }

  closed_connections_.emplace_back(std::move(it->second));
  id_to_connection_.erase(it);
  delegate_->OnClose(connection_id);

  // The call stack might have callbacks which still have the pointer of
  // connection. Instead of referencing connection with ID all the time,
  // destroys the connection in next run loop to make sure any pending
  // callbacks in the call stack return. List of closed Connections is owned
  // by `this` in case `this` is destroyed before the task runs. Connections may
  // not outlive `this`.
  base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE, base::BindOnce(&HttpServer::DestroyClosedConnections,
                                weak_ptr_factory_.GetWeakPtr()));
}

int HttpServer::GetLocalAddress(IPEndPoint* address) {
  return server_socket_->GetLocalAddress(address);
}

void HttpServer::SetReceiveBufferSize(int connection_id, int32_t size) {
  HttpConnection* connection = FindConnection(connection_id);
  if (connection) {
    connection->read_buf()->set_max_buffer_size(size);
  }
}

void HttpServer::SetSendBufferSize(int connection_id, int32_t size) {
  HttpConnection* connection = FindConnection(connection_id);
  if (connection) {
    connection->write_buf()->set_max_buffer_size(size);
  }
}

void HttpServer::DoAcceptLoop() {
  int rv;
  do {
    rv = server_socket_->Accept(&accepted_socket_,
                                base::BindOnce(&HttpServer::OnAcceptCompleted,
                                               weak_ptr_factory_.GetWeakPtr()));
    if (rv == ERR_IO_PENDING) {
      return;
    }
    rv = HandleAcceptResult(rv);
  } while (rv == OK);
}

void HttpServer::OnAcceptCompleted(int rv) {
  if (HandleAcceptResult(rv) == OK) {
    DoAcceptLoop();
  }
}

int HttpServer::HandleAcceptResult(int rv) {
  if (rv < 0) {
    LOG(ERROR) << "Accept error: rv=" << rv;
    return rv;
  }

  std::unique_ptr<HttpConnection> connection_ptr =
      std::make_unique<HttpConnection>(++last_id_, std::move(accepted_socket_));
  HttpConnection* connection = connection_ptr.get();
  id_to_connection_[connection->id()] = std::move(connection_ptr);
  delegate_->OnConnect(connection->id());
  if (!HasClosedConnection(connection)) {
    DoReadLoop(connection);
  }
  return OK;
}

void HttpServer::DoReadLoop(HttpConnection* connection) {
  int rv;
  do {
    HttpConnection::ReadIOBuffer* read_buf = connection->read_buf();
    // Increases read buffer size if necessary.
    if (read_buf->RemainingCapacity() == 0 && !read_buf->IncreaseCapacity()) {
      Close(connection->id());
      return;
    }

    rv = connection->socket()->Read(
        read_buf, read_buf->RemainingCapacity(),
        base::BindOnce(&HttpServer::OnReadCompleted,
                       weak_ptr_factory_.GetWeakPtr(), connection->id()));
    if (rv == ERR_IO_PENDING) {
      return;
    }
    rv = HandleReadResult(connection, rv);
  } while (rv == OK);
}

void HttpServer::OnReadCompleted(int connection_id, int rv) {
  HttpConnection* connection = FindConnection(connection_id);
  if (!connection) {  // It might be closed right before by write error.
    return;
  }

  if (HandleReadResult(connection, rv) == OK) {
    DoReadLoop(connection);
  }
}

int HttpServer::HandleReadResult(HttpConnection* connection, int rv) {
  if (rv <= 0) {
    Close(connection->id());
    return rv == 0 ? ERR_CONNECTION_CLOSED : rv;
  }

  HttpConnection::ReadIOBuffer* read_buf = connection->read_buf();
  read_buf->DidRead(rv);

  // Handles http requests or websocket messages.
  while (!read_buf->readable_bytes().empty()) {
    if (connection->web_socket()) {
      std::string message;
      WebSocketParseResult result = connection->web_socket()->Read(&message);
      if (result == WebSocketParseResult::FRAME_INCOMPLETE) {
        break;
      }

      if (result == WebSocketParseResult::FRAME_CLOSE ||
          result == WebSocketParseResult::FRAME_ERROR) {
        Close(connection->id());
        return ERR_CONNECTION_CLOSED;
      }
      if (result == WebSocketParseResult::FRAME_OK_FINAL) {
        delegate_->OnWebSocketMessage(connection->id(), std::move(message));
      }
      if (HasClosedConnection(connection)) {
        return ERR_CONNECTION_CLOSED;
      }
      continue;
    }

    // Reparse the headers on each read until the entire request is available.
    const auto bytes = read_buf->readable_bytes();
    const auto parsed =
        server_request::parse_request(rust::Slice<const uint8_t>(bytes));
    using Action = server_request::RequestAction;
    if (parsed.action == Action::IncompleteHeaders) {
      break;
    }
    if (parsed.action == Action::UnsupportedProtocol) {
      LogUnsupportedProtocol(parsed, bytes);
    }
    if (parsed.action == Action::InvalidHeaders ||
        parsed.action == Action::UnsupportedProtocol) {
      Close(connection->id());
      return ERR_CONNECTION_CLOSED;
    }

    HttpServerRequestInfo request;
    PopulateRequest(parsed, bytes, request);
    connection->socket()->GetPeerAddress(&request.peer);

    if (parsed.action == Action::Upgrade) {
      connection->SetWebSocket(std::make_unique<WebSocket>(this, connection));
      read_buf->DidConsume(parsed.position);
      delegate_->OnWebSocketRequest(connection->id(), request);
      if (HasClosedConnection(connection)) {
        return ERR_CONNECTION_CLOSED;
      }
      continue;
    }

    if (parsed.action == Action::InvalidContentLength) {
      SendResponse(connection->id(),
                   HttpServerResponseInfo::CreateFor500(
                       "request content-length too big or unknown."),
                   kHttpServerErrorResponseTrafficAnnotation);
      Close(connection->id());
      return ERR_CONNECTION_CLOSED;
    }
    if (parsed.action == Action::IncompleteBody) {
      break;
    }

    request.data = base::as_string_view(
        bytes.subspan(parsed.position, parsed.body_length));
    read_buf->DidConsume(parsed.position + parsed.body_length);
    delegate_->OnHttpRequest(connection->id(), request);
    if (HasClosedConnection(connection)) {
      return ERR_CONNECTION_CLOSED;
    }
  }

  return OK;
}

void HttpServer::DoWriteLoop(HttpConnection* connection,
                             NetworkTrafficAnnotationTag traffic_annotation) {
  int rv = OK;
  HttpConnection::QueuedWriteIOBuffer* write_buf = connection->write_buf();
  while (rv == OK && write_buf->GetSizeToWrite() > 0) {
    rv = connection->socket()->Write(
        write_buf, write_buf->GetSizeToWrite(),
        base::BindOnce(&HttpServer::OnWriteCompleted,
                       weak_ptr_factory_.GetWeakPtr(), connection->id(),
                       traffic_annotation),
        traffic_annotation);
    if (rv == ERR_IO_PENDING || rv == OK) {
      return;
    }
    rv = HandleWriteResult(connection, rv);
  }
}

void HttpServer::OnWriteCompleted(
    int connection_id,
    NetworkTrafficAnnotationTag traffic_annotation,
    int rv) {
  HttpConnection* connection = FindConnection(connection_id);
  if (!connection) {  // It might be closed right before by read error.
    return;
  }

  if (HandleWriteResult(connection, rv) == OK) {
    DoWriteLoop(connection, traffic_annotation);
  }
}

int HttpServer::HandleWriteResult(HttpConnection* connection, int rv) {
  if (rv < 0) {
    Close(connection->id());
    return rv;
  }

  connection->write_buf()->DidConsume(rv);
  return OK;
}

bool HttpServer::ParseHeaders(base::span<const uint8_t> data,
                              HttpServerRequestInfo* info,
                              size_t* ppos) {
  const auto parsed =
      server_request::parse_headers(rust::Slice<const uint8_t>(data), *ppos);
  PopulateRequest(parsed, data, *info);
  *ppos = parsed.position;

  using Action = server_request::RequestAction;
  if (parsed.action == Action::UnsupportedProtocol) {
    LogUnsupportedProtocol(parsed, data);
  }
  return parsed.action != Action::InvalidHeaders &&
         parsed.action != Action::UnsupportedProtocol;
}

HttpConnection* HttpServer::FindConnection(int connection_id) {
  auto it = id_to_connection_.find(connection_id);
  if (it == id_to_connection_.end()) {
    return nullptr;
  }
  return it->second.get();
}

// This is called after any delegate callbacks are called to check if Close()
// has been called during callback processing. Using the pointer of connection,
// |connection| is safe here because Close() deletes the connection in next run
// loop.
bool HttpServer::HasClosedConnection(HttpConnection* connection) {
  return FindConnection(connection->id()) != connection;
}

void HttpServer::DestroyClosedConnections() {
  closed_connections_.clear();
}

}  // namespace net
