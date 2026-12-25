// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/websockets/websocket_channel.h"

#include <limits.h>  // for INT_MAX
#include <stddef.h>
#include <stdint.h>

#include <optional>
#include <ostream>
#include <string_view>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/location.h"
#include "base/logging.h"
#include "base/memory/raw_ptr.h"
#include "base/notreached.h"
#include "base/numerics/safe_conversions.h"
#include "base/strings/stringprintf.h"
#include "base/time/time.h"
#include "base/values.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/http/http_response_headers.h"
#include "net/log/net_log_capture_mode.h"
#include "net/log/net_log_event_type.h"
#include "net/log/net_log_source_type.h"
#include "net/log/net_log_with_source.h"
#include "net/storage_access_api/status.h"
#include "net/traffic_annotation/network_traffic_annotation.h"
#include "net/url_request/url_request_context.h"
#include "net/websockets/websocket_errors.h"
#include "net/websockets/websocket_event_interface.h"
#include "net/websockets/websocket_frame.h"
#include "net/websockets/websocket_handshake_request_info.h"
#include "net/websockets/websocket_handshake_response_info.h"
#include "net/websockets/websocket_protocol.rs.h"
#include "net/websockets/websocket_stream.h"

namespace net {
class AuthChallengeInfo;
class AuthCredentials;
class SSLInfo;

namespace {

namespace protocol = websocket_protocol;

using protocol::FrameAction;
using protocol::StartClose;

// Timeout for waiting for the server to acknowledge a closing handshake.
constexpr int kClosingHandshakeTimeoutSeconds = 60;
// We wait for the server to close the underlying connection as recommended in
// https://tools.ietf.org/html/rfc6455#section-7.1.1
// We don't use 2MSL since there're server implementations that don't follow
// the recommendation and wait for the client to close the underlying
// connection. It leads to unnecessarily long time before CloseEvent
// invocation. We want to avoid this rather than strictly following the spec
// recommendation.
constexpr int kUnderlyingConnectionCloseTimeoutSeconds = 2;

using ChannelState = WebSocketChannel::ChannelState;

base::DictValue NetLogFailParam(uint16_t code,
                                std::string_view reason,
                                std::string_view message) {
  base::DictValue dict;
  dict.Set("code", code);
  dict.Set("reason", reason);
  dict.Set("internal_reason", message);
  return dict;
}

}  // namespace

struct WebSocketChannel::Protocol {
  rust::Box<protocol::ChannelProtocol> state = protocol::new_channel_protocol();
};

// A class to encapsulate a set of frames and information about the size of
// those frames.
class WebSocketChannel::SendBuffer {
 public:
  SendBuffer() = default;

  // Add a WebSocketFrame to the buffer and increase total_bytes_.
  void AddFrame(std::unique_ptr<WebSocketFrame> chunk,
                scoped_refptr<IOBuffer> buffer);

  // Return a pointer to the frames_ for write purposes.
  std::vector<std::unique_ptr<WebSocketFrame>>* frames() { return &frames_; }

 private:
  // References of each WebSocketFrame.data;
  std::vector<scoped_refptr<IOBuffer>> buffers_;
  // The frames_ that will be sent in the next call to WriteFrames().
  // Note: The frames_ can contain non-owning pointers to buffers_.
  std::vector<std::unique_ptr<WebSocketFrame>> frames_;

  // The total size of the payload data in |frames_|. This will be used to
  // measure the throughput of the link.
  // TODO(ricea): Measure the throughput of the link.
  uint64_t total_bytes_ = 0;
};

void WebSocketChannel::SendBuffer::AddFrame(
    std::unique_ptr<WebSocketFrame> frame,
    scoped_refptr<IOBuffer> buffer) {
  total_bytes_ += frame->header.payload_length;
  frames_.push_back(std::move(frame));
  buffers_.push_back(std::move(buffer));
}

// Implementation of WebSocketStream::ConnectDelegate that simply forwards the
// calls on to the WebSocketChannel that created it.
class WebSocketChannel::ConnectDelegate
    : public WebSocketStream::ConnectDelegate {
 public:
  explicit ConnectDelegate(WebSocketChannel* creator) : creator_(creator) {}

  ConnectDelegate(const ConnectDelegate&) = delete;
  ConnectDelegate& operator=(const ConnectDelegate&) = delete;

  void OnCreateRequest(URLRequest* request) override {
    creator_->OnCreateURLRequest(request);
  }

  int OnURLRequestConnected(URLRequest* request,
                            const TransportInfo& info,
                            CompletionOnceCallback callback) override {
    return creator_->OnURLRequestConnected(request, info, std::move(callback));
  }

  void OnSuccess(
      std::unique_ptr<WebSocketStream> stream,
      std::unique_ptr<WebSocketHandshakeResponseInfo> response) override {
    creator_->OnConnectSuccess(std::move(stream), std::move(response));
    // |this| may have been deleted.
  }

  void OnFailure(const std::string& message,
                 int net_error,
                 std::optional<int> response_code) override {
    creator_->OnConnectFailure(message, net_error, response_code);
    // |this| has been deleted.
  }

  void OnStartOpeningHandshake(
      std::unique_ptr<WebSocketHandshakeRequestInfo> request) override {
    creator_->OnStartOpeningHandshake(std::move(request));
  }

  void OnSSLCertificateError(
      std::unique_ptr<WebSocketEventInterface::SSLErrorCallbacks>
          ssl_error_callbacks,
      int net_error,
      const SSLInfo& ssl_info,
      bool fatal) override {
    creator_->OnSSLCertificateError(std::move(ssl_error_callbacks), net_error,
                                    ssl_info, fatal);
  }

  int OnAuthRequired(const AuthChallengeInfo& auth_info,
                     scoped_refptr<HttpResponseHeaders> headers,
                     const IPEndPoint& remote_endpoint,
                     base::OnceCallback<void(const AuthCredentials*)> callback,
                     std::optional<AuthCredentials>* credentials) override {
    return creator_->OnAuthRequired(auth_info, std::move(headers),
                                    remote_endpoint, std::move(callback),
                                    credentials);
  }

 private:
  // A pointer to the WebSocketChannel that created this object. There is no
  // danger of this pointer being stale, because deleting the WebSocketChannel
  // cancels the connect process, deleting this object and preventing its
  // callbacks from being called.
  const raw_ptr<WebSocketChannel> creator_;
};

WebSocketChannel::WebSocketChannel(
    std::unique_ptr<WebSocketEventInterface> event_interface,
    URLRequestContext* url_request_context)
    : event_interface_(std::move(event_interface)),
      url_request_context_(url_request_context),
      closing_handshake_timeout_(
          base::Seconds(kClosingHandshakeTimeoutSeconds)),
      underlying_connection_close_timeout_(
          base::Seconds(kUnderlyingConnectionCloseTimeoutSeconds)),
      protocol_(std::make_unique<Protocol>()),
      creation_time_(base::TimeTicks::Now()),
      net_log_(NetLogWithSource::Make(url_request_context->net_log(),
                                      NetLogSourceType::WEBSOCKET_CHANNEL)) {
  net_log_.BeginEvent(NetLogEventType::WEBSOCKET_ALIVE,
                      [&](NetLogCaptureMode capture_mode) {
                        return GetStateAsValue(capture_mode);
                      });
}

WebSocketChannel::~WebSocketChannel() {
  net_log_.EndEvent(NetLogEventType::WEBSOCKET_ALIVE);
  // The stream may hold a pointer to read_frames_, and so it needs to be
  // destroyed first.
  stream_.reset();
  // The timer may have a callback pointing back to us, so stop it just in case
  // someone decides to run the event loop from their destructor.
  close_timer_.Stop();
}

// static
const char* WebSocketChannel::StateToString(State state) {
  switch (state) {
    case FRESHLY_CONSTRUCTED:
      return "FRESHLY_CONSTRUCTED";
    case CONNECTING:
      return "CONNECTING";
    case CONNECTED:
      return "CONNECTED";
    case SEND_CLOSED:
      return "SEND_CLOSED";
    case RECV_CLOSED:
      return "RECV_CLOSED";
    case CLOSE_WAIT:
      return "CLOSE_WAIT";
    case CLOSED:
      return "CLOSED";
  }
  NOTREACHED();
}

base::DictValue WebSocketChannel::GetStateAsValue(
    NetLogCaptureMode capture_mode) const {
  return base::DictValue()
      .Set("url", SanitizeUrlForNetLog(socket_url_, capture_mode))
      .Set("state", StateToString(state_));
}

void WebSocketChannel::SendAddChannelRequest(
    const GURL& socket_url,
    const std::vector<std::string>& requested_subprotocols,
    const url::Origin& origin,
    StorageAccessApiStatus storage_access_api_status,
    const IsolationInfo& isolation_info,
    const HttpRequestHeaders& additional_headers,
    WebSocketPriorityHint priority_hint,
    NetworkTrafficAnnotationTag traffic_annotation,
    handles::NetworkHandle target_network) {
  SendAddChannelRequestWithSuppliedCallback(
      socket_url, requested_subprotocols, origin, storage_access_api_status,
      isolation_info, additional_headers, priority_hint, traffic_annotation,
      base::BindOnce(&WebSocketStream::CreateAndConnectStream), target_network);
}

void WebSocketChannel::SetState(State new_state) {
  using protocol::Phase;
  static_assert(FRESHLY_CONSTRUCTED ==
                static_cast<int>(Phase::FreshlyConstructed));
  static_assert(CONNECTING == static_cast<int>(Phase::Connecting));
  static_assert(CONNECTED == static_cast<int>(Phase::Connected));
  static_assert(SEND_CLOSED == static_cast<int>(Phase::SendClosed));
  static_assert(RECV_CLOSED == static_cast<int>(Phase::RecvClosed));
  static_assert(CLOSE_WAIT == static_cast<int>(Phase::CloseWait));
  static_assert(CLOSED == static_cast<int>(Phase::Closed));
  DCHECK_NE(state_, new_state);

  State old_state = state_;
  state_ = new_state;

  net_log_.AddEvent(NetLogEventType::WEBSOCKET_STATE_CHANGED,
                    [old_state, new_state] {
                      return base::DictValue()
                          .Set("old_state", StateToString(old_state))
                          .Set("new_state", StateToString(new_state));
                    });
}

bool WebSocketChannel::InClosingState() const {
  // The state RECV_CLOSED is not supported here, because it is only used in one
  // code path and should not leak into the code in general.
  DCHECK_NE(RECV_CLOSED, state_)
      << "InClosingState called with state_ == RECV_CLOSED";
  return protocol::in_closing_state(static_cast<protocol::Phase>(state_));
}

WebSocketChannel::ChannelState WebSocketChannel::SendFrame(
    bool fin,
    WebSocketFrameHeader::OpCode op_code,
    scoped_refptr<IOBuffer> buffer,
    size_t buffer_size) {
  DCHECK_LE(buffer_size, static_cast<size_t>(INT_MAX));
  DCHECK(stream_) << "Got SendFrame without a connection established; fin="
                  << fin << " op_code=" << op_code
                  << " buffer_size=" << buffer_size;

  if (InClosingState()) {
    DVLOG(1) << "SendFrame called in state " << state_
             << ". This may be a bug, or a harmless race.";
    return CHANNEL_ALIVE;
  }

  DCHECK_EQ(state_, CONNECTED);

  DCHECK(WebSocketFrameHeader::IsKnownDataOpCode(op_code))
      << "Got SendFrame with bogus op_code " << op_code << " fin=" << fin
      << " buffer_size=" << buffer_size;

  if (!protocol_->state->send_data(
          op_code, fin,
          base::SpanToRustSlice(buffer_size ? buffer->first(buffer_size)
                                            : base::span<uint8_t>()))) {
    // TODO(ricea): Kill renderer.
    FailChannel("Browser sent a text frame containing invalid UTF-8",
                kWebSocketErrorGoingAway, "");
    return CHANNEL_DELETED;
  }

  return SendFrameInternal(fin, op_code, std::move(buffer), buffer_size);
  // |this| may have been deleted.
}

ChannelState WebSocketChannel::StartClosingHandshake(
    uint16_t code,
    const std::string& reason) {
  DCHECK_NE(RECV_CLOSED, state_);
  switch (protocol::start_close(static_cast<protocol::Phase>(state_),
                                has_received_close_frame_)) {
    case StartClose::Ignore:
      // The associated renderer can be killed while the channel is closing.
      DVLOG(1) << "StartClosingHandshake called in state " << state_
               << ". This may be a bug, or a harmless race.";
      return CHANNEL_ALIVE;
    case StartClose::Respond:
      // The renderer no longer needs the queued data frames.
      return RespondToClosingHandshake();
    case StartClose::AbortConnect:
      stream_request_.reset();
      SetState(CLOSED);
      DoDropChannel(false, kWebSocketErrorAbnormalClosure, "");
      return CHANNEL_DELETED;
    case StartClose::Send:
      break;
  }
  DCHECK_EQ(state_, CONNECTED);

  DCHECK(!close_timer_.IsRunning());
  // This use of base::Unretained() is safe because we stop the timer in the
  // destructor.
  close_timer_.Start(
      FROM_HERE, closing_handshake_timeout_,
      base::BindOnce(&WebSocketChannel::CloseTimeout, base::Unretained(this)));

  const auto close = protocol::select_close(
      code, base::SpanToRustSlice(base::as_byte_span(reason)));
  if (SendClose(close.code, close.include_reason ? reason : std::string()) ==
      CHANNEL_DELETED) {
    return CHANNEL_DELETED;
  }
  DCHECK_EQ(CONNECTED, state_);
  SetState(SEND_CLOSED);
  return CHANNEL_ALIVE;
}

void WebSocketChannel::SendAddChannelRequestForTesting(
    const GURL& socket_url,
    const std::vector<std::string>& requested_subprotocols,
    const url::Origin& origin,
    StorageAccessApiStatus storage_access_api_status,
    const IsolationInfo& isolation_info,
    const HttpRequestHeaders& additional_headers,
    WebSocketPriorityHint priority_hint,
    NetworkTrafficAnnotationTag traffic_annotation,
    WebSocketStreamRequestCreationCallback callback,
    handles::NetworkHandle target_network) {
  SendAddChannelRequestWithSuppliedCallback(
      socket_url, requested_subprotocols, origin, storage_access_api_status,
      isolation_info, additional_headers, priority_hint, traffic_annotation,
      std::move(callback), target_network);
}

void WebSocketChannel::SetClosingHandshakeTimeoutForTesting(
    base::TimeDelta delay) {
  closing_handshake_timeout_ = delay;
}

void WebSocketChannel::SetUnderlyingConnectionCloseTimeoutForTesting(
    base::TimeDelta delay) {
  underlying_connection_close_timeout_ = delay;
}

void WebSocketChannel::SendAddChannelRequestWithSuppliedCallback(
    const GURL& socket_url,
    const std::vector<std::string>& requested_subprotocols,
    const url::Origin& origin,
    StorageAccessApiStatus storage_access_api_status,
    const IsolationInfo& isolation_info,
    const HttpRequestHeaders& additional_headers,
    WebSocketPriorityHint priority_hint,
    NetworkTrafficAnnotationTag traffic_annotation,
    WebSocketStreamRequestCreationCallback callback,
    handles::NetworkHandle target_network) {
  DCHECK_EQ(FRESHLY_CONSTRUCTED, state_);
  CHECK(socket_url.SchemeIsWSOrWSS());

  socket_url_ = socket_url;
  auto connect_delegate = std::make_unique<ConnectDelegate>(this);
  stream_request_ = std::move(callback).Run(
      socket_url_, requested_subprotocols, origin, storage_access_api_status,
      isolation_info, additional_headers, url_request_context_.get(),
      NetLogWithSource(), priority_hint, traffic_annotation,
      std::move(connect_delegate), target_network);
  SetState(CONNECTING);
}

void WebSocketChannel::OnCreateURLRequest(URLRequest* request) {
  event_interface_->OnCreateURLRequest(request);
}

int WebSocketChannel::OnURLRequestConnected(URLRequest* request,
                                            const TransportInfo& info,
                                            CompletionOnceCallback callback) {
  return event_interface_->OnURLRequestConnected(request, info,
                                                 std::move(callback));
}

void WebSocketChannel::OnConnectSuccess(
    std::unique_ptr<WebSocketStream> stream,
    std::unique_ptr<WebSocketHandshakeResponseInfo> response) {
  DCHECK(stream);
  DCHECK_EQ(CONNECTING, state_);

  stream_ = std::move(stream);

  SetState(CONNECTED);

  // |stream_request_| is not used once the connection has succeeded.
  stream_request_.reset();

  event_interface_->OnAddChannelResponse(
      std::move(response), stream_->GetSubProtocol(), stream_->GetExtensions());
  // |this| may have been deleted after OnAddChannelResponse.
}

void WebSocketChannel::OnConnectFailure(const std::string& message,
                                        int net_error,
                                        std::optional<int> response_code) {
  DCHECK_EQ(CONNECTING, state_);

  // Copy the message before we delete its owner.
  std::string message_copy = message;

  SetState(CLOSED);
  stream_request_.reset();

  event_interface_->OnFailChannel(message_copy, net_error, response_code);
  // |this| has been deleted.
}

void WebSocketChannel::OnSSLCertificateError(
    std::unique_ptr<WebSocketEventInterface::SSLErrorCallbacks>
        ssl_error_callbacks,
    int net_error,
    const SSLInfo& ssl_info,
    bool fatal) {
  event_interface_->OnSSLCertificateError(
      std::move(ssl_error_callbacks), socket_url_, net_error, ssl_info, fatal);
}

int WebSocketChannel::OnAuthRequired(
    const AuthChallengeInfo& auth_info,
    scoped_refptr<HttpResponseHeaders> response_headers,
    const IPEndPoint& remote_endpoint,
    base::OnceCallback<void(const AuthCredentials*)> callback,
    std::optional<AuthCredentials>* credentials) {
  return event_interface_->OnAuthRequired(
      auth_info, std::move(response_headers), remote_endpoint,
      std::move(callback), credentials);
}

void WebSocketChannel::OnStartOpeningHandshake(
    std::unique_ptr<WebSocketHandshakeRequestInfo> request) {
  event_interface_->OnStartOpeningHandshake(std::move(request));
}

ChannelState WebSocketChannel::WriteFrames() {
  int result = OK;
  do {
    // This use of base::Unretained is safe because this object owns the
    // WebSocketStream and destroying it cancels all callbacks.
    result = stream_->WriteFrames(
        data_being_sent_->frames(),
        base::BindOnce(base::IgnoreResult(&WebSocketChannel::OnWriteDone),
                       base::Unretained(this), false));
    if (result != ERR_IO_PENDING) {
      if (OnWriteDone(true, result) == CHANNEL_DELETED) {
        return CHANNEL_DELETED;
      }
      // OnWriteDone() returns CHANNEL_DELETED on error. Here |state_| is
      // guaranteed to be the same as before OnWriteDone() call.
    }
  } while (result == OK && data_being_sent_);
  return CHANNEL_ALIVE;
}

ChannelState WebSocketChannel::OnWriteDone(bool synchronous, int result) {
  DCHECK_NE(FRESHLY_CONSTRUCTED, state_);
  DCHECK_NE(CONNECTING, state_);
  DCHECK_NE(ERR_IO_PENDING, result);
  DCHECK(data_being_sent_);
  switch (result) {
    case OK:
      if (data_to_send_next_) {
        data_being_sent_ = std::move(data_to_send_next_);
        if (!synchronous) {
          return WriteFrames();
        }
      } else {
        data_being_sent_.reset();
        event_interface_->OnSendDataFrameDone();
      }
      return CHANNEL_ALIVE;

      // If a recoverable error condition existed, it would go here.

    default:
      DCHECK_LT(result, 0)
          << "WriteFrames() should only return OK or ERR_ codes";

      stream_->Close();
      SetState(CLOSED);
      DoDropChannel(false, kWebSocketErrorAbnormalClosure, "");
      return CHANNEL_DELETED;
  }
}

ChannelState WebSocketChannel::ReadFrames() {
  DCHECK(stream_);
  DCHECK(state_ == CONNECTED || state_ == SEND_CLOSED || state_ == CLOSE_WAIT);
  DCHECK(read_frames_.empty());
  if (is_reading_) {
    return CHANNEL_ALIVE;
  }

  if (!InClosingState() && has_received_close_frame_) {
    DCHECK(!event_interface_->HasPendingDataFrames());
    // We've been waiting for the client to consume the frames before
    // responding to the closing handshake initiated by the server.
    if (RespondToClosingHandshake() == CHANNEL_DELETED) {
      return CHANNEL_DELETED;
    }
  }

  // TODO(crbug.com/41479064): Remove this CHECK.
  CHECK(event_interface_);
  while (!event_interface_->HasPendingDataFrames()) {
    DCHECK(stream_);
    // This use of base::Unretained is safe because this object owns the
    // WebSocketStream, and any pending reads will be cancelled when it is
    // destroyed.
    const int result = stream_->ReadFrames(
        &read_frames_,
        base::BindOnce(base::IgnoreResult(&WebSocketChannel::OnReadDone),
                       base::Unretained(this), false));
    if (result == ERR_IO_PENDING) {
      is_reading_ = true;
      return CHANNEL_ALIVE;
    }
    if (OnReadDone(true, result) == CHANNEL_DELETED) {
      return CHANNEL_DELETED;
    }
    DCHECK_NE(CLOSED, state_);
    // TODO(crbug.com/41479064): Remove this CHECK.
    CHECK(event_interface_);
  }
  return CHANNEL_ALIVE;
}

ChannelState WebSocketChannel::OnReadDone(bool synchronous, int result) {
  DVLOG(3) << "WebSocketChannel::OnReadDone synchronous?" << synchronous
           << ", result=" << result
           << ", read_frames_.size=" << read_frames_.size();
  DCHECK_NE(FRESHLY_CONSTRUCTED, state_);
  DCHECK_NE(CONNECTING, state_);
  DCHECK_NE(ERR_IO_PENDING, result);
  switch (result) {
    case OK:
      // ReadFrames() must use ERR_CONNECTION_CLOSED for a closed connection
      // with no data read, not an empty response.
      DCHECK(!read_frames_.empty())
          << "ReadFrames() returned OK, but nothing was read.";
      for (auto& read_frame : read_frames_) {
        if (HandleFrame(std::move(read_frame)) == CHANNEL_DELETED) {
          return CHANNEL_DELETED;
        }
      }
      read_frames_.clear();
      DCHECK_NE(CLOSED, state_);
      if (!synchronous) {
        is_reading_ = false;
        if (!event_interface_->HasPendingDataFrames()) {
          return ReadFrames();
        }
      }
      return CHANNEL_ALIVE;

    case ERR_WS_PROTOCOL_ERROR:
      // This could be kWebSocketErrorProtocolError (specifically, non-minimal
      // encoding of payload length) or kWebSocketErrorMessageTooBig, or an
      // extension-specific error.
      FailChannel("Invalid frame header", kWebSocketErrorProtocolError,
                  "WebSocket Protocol Error");
      return CHANNEL_DELETED;

    default:
      DCHECK_LT(result, 0)
          << "ReadFrames() should only return OK or ERR_ codes";

      stream_->Close();
      SetState(CLOSED);

      DropAfterClose(result == ERR_CONNECTION_CLOSED);
      return CHANNEL_DELETED;
  }
}

ChannelState WebSocketChannel::HandleFrame(
    std::unique_ptr<WebSocketFrame> frame) {
  const auto& header = frame->header;
  const auto opcode = header.opcode;
  DCHECK(header.masked || !WebSocketFrameHeader::IsKnownControlOpCode(opcode) ||
         header.final);
  const auto payload = base::as_chars(frame->payload);
  const auto decision = protocol_->state->receive_frame(
      static_cast<protocol::Phase>(state_), has_received_close_frame_, opcode,
      header.final, header.masked,
      header.reserved1 || header.reserved2 || header.reserved3,
      base::SpanToRustSlice(base::as_byte_span(payload)));

  if (decision.action != FrameAction::Masked &&
      decision.action != FrameAction::Reserved) {
    DCHECK_NE(RECV_CLOSED, state_) << "HandleFrame() does not support being "
                                      "called re-entrantly from within "
                                      "SendClose()";
    DCHECK_NE(CLOSED, state_);
  }

  switch (decision.action) {
    case FrameAction::Masked:
      FailChannel(
          "A server must not mask any frames that it sends to the client.",
          kWebSocketErrorProtocolError, "Masked frame from server");
      return CHANNEL_DELETED;

    case FrameAction::Reserved:
      FailChannel(base::StringPrintf(
                      "One or more reserved bits are on: reserved1 = %d, "
                      "reserved2 = %d, reserved3 = %d",
                      static_cast<int>(header.reserved1),
                      static_cast<int>(header.reserved2),
                      static_cast<int>(header.reserved3)),
                  kWebSocketErrorProtocolError, "Invalid reserved bit");
      return CHANNEL_DELETED;

    case FrameAction::AfterClose: {
      const auto name = protocol::frame_type(opcode);
      FailChannel(
          std::string(name.data(), name.size()) + " received after close",
          kWebSocketErrorProtocolError, "");
      return CHANNEL_DELETED;
    }

    case FrameAction::Unknown:
      FailChannel(base::StringPrintf("Unrecognized frame opcode: %d", opcode),
                  kWebSocketErrorProtocolError, "Unknown opcode");
      return CHANNEL_DELETED;

    case FrameAction::Ping:
    case FrameAction::IgnorePing:
      DVLOG(1) << "Got Ping of size " << payload.size();
      if (decision.action == FrameAction::Ping) {
        auto buffer = base::MakeRefCounted<VectorIOBuffer>(
            std::vector<uint8_t>(payload.begin(), payload.end()));
        return SendFrameInternal(true, WebSocketFrameHeader::kOpCodePong,
                                 std::move(buffer), payload.size());
      }
      DVLOG(3) << "Ignored ping in state " << state_;
      return CHANNEL_ALIVE;

    case FrameAction::Pong:
      DVLOG(1) << "Got Pong of size " << payload.size();
      return CHANNEL_ALIVE;

    case FrameAction::Close: {
      uint16_t code = kWebSocketNormalClosure;
      std::string reason;
      std::string message;
      if (!ParseClose(payload, &code, &reason, &message)) {
        FailChannel(message, code, reason);
        return CHANNEL_DELETED;
      }
      return HandleCloseFrame(code, reason);
    }

    default:
      DVLOG(3) << "WebSocketChannel::HandleDataFrame opcode=" << opcode
               << ", final?" << header.final
               << ", data=" << (void*)payload.data()
               << ", size=" << payload.size();
      break;
  }

  switch (decision.action) {
    case FrameAction::DataWhileClosing:
      DVLOG(3) << "Ignored data packet received in state " << state_;
      return CHANNEL_ALIVE;
    case FrameAction::DataAfterPeerClose:
      DVLOG(3) << "Ignored data packet as we've received a close frame.";
      return CHANNEL_ALIVE;
    case FrameAction::UnexpectedContinuation:
      FailChannel("Received unexpected continuation frame.",
                  kWebSocketErrorProtocolError, "Unexpected continuation");
      return CHANNEL_DELETED;
    case FrameAction::UnfinishedMessage:
      FailChannel(
          "Received start of new message but previous message is unfinished.",
          kWebSocketErrorProtocolError, "Previous data frame unfinished");
      return CHANNEL_DELETED;
    case FrameAction::InvalidText:
      FailChannel("Could not decode a text frame as UTF-8.",
                  kWebSocketErrorProtocolError, "Invalid UTF-8 in text frame");
      return CHANNEL_DELETED;
    case FrameAction::SkipEmptyFragment:
      return CHANNEL_ALIVE;
    case FrameAction::Data:
      event_interface_->OnDataFrame(header.final, decision.opcode, payload);
      return CHANNEL_ALIVE;
    default:
      NOTREACHED();
  }
}

ChannelState WebSocketChannel::HandleCloseFrame(uint16_t code,
                                                const std::string& reason) {
  DVLOG(1) << "Got Close with code " << code;
  switch (protocol::receive_close(static_cast<protocol::Phase>(state_))) {
    case protocol::ReceiveClose::Initiate:
      has_received_close_frame_ = true;
      received_close_code_ = code;
      received_close_reason_ = reason;
      if (event_interface_->HasPendingDataFrames()) {
        // We have some data to be sent to the renderer before sending this
        // frame.
        return CHANNEL_ALIVE;
      }
      return RespondToClosingHandshake();

    case protocol::ReceiveClose::Acknowledge:
      SetState(CLOSE_WAIT);
      DCHECK(close_timer_.IsRunning());
      close_timer_.Stop();
      // This use of base::Unretained() is safe because we stop the timer
      // in the destructor.
      close_timer_.Start(FROM_HERE, underlying_connection_close_timeout_,
                         base::BindOnce(&WebSocketChannel::CloseTimeout,
                                        base::Unretained(this)));

      // From RFC6455 section 7.1.5: "Each endpoint
      // will see the status code sent by the other end as _The WebSocket
      // Connection Close Code_."
      has_received_close_frame_ = true;
      received_close_code_ = code;
      received_close_reason_ = reason;
      break;

    case protocol::ReceiveClose::Unexpected:
      LOG(DFATAL) << "Got Close in unexpected state " << state_;
      break;
  }
  return CHANNEL_ALIVE;
}

ChannelState WebSocketChannel::RespondToClosingHandshake() {
  DCHECK(has_received_close_frame_);
  DCHECK_EQ(CONNECTED, state_);
  SetState(RECV_CLOSED);
  if (SendClose(received_close_code_, received_close_reason_) ==
      CHANNEL_DELETED) {
    return CHANNEL_DELETED;
  }
  DCHECK_EQ(RECV_CLOSED, state_);

  SetState(CLOSE_WAIT);
  DCHECK(!close_timer_.IsRunning());
  // This use of base::Unretained() is safe because we stop the timer
  // in the destructor.
  close_timer_.Start(
      FROM_HERE, underlying_connection_close_timeout_,
      base::BindOnce(&WebSocketChannel::CloseTimeout, base::Unretained(this)));

  event_interface_->OnClosingHandshake();
  return CHANNEL_ALIVE;
}

ChannelState WebSocketChannel::SendFrameInternal(
    bool fin,
    WebSocketFrameHeader::OpCode op_code,
    scoped_refptr<IOBuffer> buffer,
    uint64_t buffer_size) {
  DCHECK(state_ == CONNECTED || state_ == RECV_CLOSED);
  DCHECK(stream_);

  auto frame = std::make_unique<WebSocketFrame>(op_code);
  WebSocketFrameHeader& header = frame->header;
  header.final = fin;
  header.masked = true;
  header.payload_length = buffer_size;
  frame->payload = buffer->first(base::checked_cast<size_t>(buffer_size));

  if (data_being_sent_) {
    // Either the link to the WebSocket server is saturated, or several messages
    // are being sent in a batch.
    if (!data_to_send_next_) {
      data_to_send_next_ = std::make_unique<SendBuffer>();
    }
    data_to_send_next_->AddFrame(std::move(frame), std::move(buffer));
    return CHANNEL_ALIVE;
  }

  data_being_sent_ = std::make_unique<SendBuffer>();
  data_being_sent_->AddFrame(std::move(frame), std::move(buffer));
  return WriteFrames();
}

void WebSocketChannel::FailChannel(const std::string& message,
                                   uint16_t code,
                                   const std::string& reason) {
  DCHECK_NE(FRESHLY_CONSTRUCTED, state_);
  DCHECK_NE(CONNECTING, state_);
  DCHECK_NE(CLOSED, state_);

  stream_->GetNetLogWithSource().AddEvent(
      net::NetLogEventType::WEBSOCKET_INVALID_FRAME,
      [&] { return NetLogFailParam(code, reason, message); });

  if (state_ == CONNECTED) {
    if (SendClose(code, reason) == CHANNEL_DELETED) {
      return;
    }
  }

  // Careful study of RFC6455 section 7.1.7 and 7.1.1 indicates the browser
  // should close the connection itself without waiting for the closing
  // handshake.
  stream_->Close();
  SetState(CLOSED);
  event_interface_->OnFailChannel(message, ERR_FAILED, std::nullopt);
}

ChannelState WebSocketChannel::SendClose(uint16_t code,
                                         const std::string& reason) {
  DCHECK(state_ == CONNECTED || state_ == RECV_CLOSED);
  DCHECK_LE(reason.size(), 123u);
  const auto encoded = protocol::encode_close_header(code, reason.size());
  auto body = base::MakeRefCounted<IOBufferWithSize>(encoded.size);
  if (encoded.size != 0) {
    auto [code_bytes, reason_bytes] = body->span().split_at<2u>();
    code_bytes.copy_from(encoded.bytes);
    reason_bytes.copy_from(base::as_byte_span(reason));
  } else {
    DCHECK(reason.empty());
  }

  return SendFrameInternal(true, WebSocketFrameHeader::kOpCodeClose,
                           std::move(body), encoded.size);
}

bool WebSocketChannel::ParseClose(base::span<const char> payload,
                                  uint16_t* code,
                                  std::string* reason,
                                  std::string* message) {
  auto result = ParseCloseFrame(payload);
  *code = result.code;
  *reason = result.reason;
  if (result.error.has_value()) {
    *message = result.error.value();
    return false;
  }
  return true;
}

void WebSocketChannel::DoDropChannel(bool was_clean,
                                     uint16_t code,
                                     const std::string& reason) {
  event_interface_->OnDropChannel(was_clean, code, reason);
}

void WebSocketChannel::CloseTimeout() {
  stream_->GetNetLogWithSource().AddEvent(
      net::NetLogEventType::WEBSOCKET_CLOSE_TIMEOUT);
  stream_->Close();
  SetState(CLOSED);
  DropAfterClose(true);
  // |this| has been deleted.
}

void WebSocketChannel::DropAfterClose(bool clean_transport) {
  const auto result = protocol::close_result(
      has_received_close_frame_, received_close_code_, clean_transport);
  DoDropChannel(
      result.was_clean, result.code,
      has_received_close_frame_ ? received_close_reason_ : std::string());
}

}  // namespace net
