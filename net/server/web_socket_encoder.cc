// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/server/web_socket_encoder.h"

#include <string_view>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/containers/span.h"
#include "base/memory/ptr_util.h"
#include "base/strings/string_view_util.h"
#include "net/base/io_buffer.h"
#include "net/base/net_export.h"
#include "net/server/web_socket_server_frames.rs.h"
#include "net/websockets/websocket_deflate_parameters.h"
#include "net/websockets/websocket_extension.h"
#include "net/websockets/websocket_extension_parser.h"
#include "net/websockets/websocket_frame.h"

namespace net {

NET_EXPORT
const char WebSocketEncoder::kClientExtensions[] =
    "permessage-deflate; client_max_window_bits";

namespace {

const int kInflaterChunkSize = 16 * 1024;

namespace frames = web_socket_server_frames;

static_assert(static_cast<int>(frames::FrameResult::Final) ==
              static_cast<int>(WebSocketParseResult::FRAME_OK_FINAL));
static_assert(static_cast<int>(frames::FrameResult::Middle) ==
              static_cast<int>(WebSocketParseResult::FRAME_OK_MIDDLE));
static_assert(static_cast<int>(frames::FrameResult::Ping) ==
              static_cast<int>(WebSocketParseResult::FRAME_PING));
static_assert(static_cast<int>(frames::FrameResult::Pong) ==
              static_cast<int>(WebSocketParseResult::FRAME_PONG));
static_assert(static_cast<int>(frames::FrameResult::Incomplete) ==
              static_cast<int>(WebSocketParseResult::FRAME_INCOMPLETE));
static_assert(static_cast<int>(frames::FrameResult::Close) ==
              static_cast<int>(WebSocketParseResult::FRAME_CLOSE));
static_assert(static_cast<int>(frames::FrameResult::Error) ==
              static_cast<int>(WebSocketParseResult::FRAME_ERROR));

rust::Slice<const uint8_t> AsRustBytes(std::string_view value) {
  const auto bytes = base::as_byte_span(value);
  return {bytes.data(), bytes.size()};
}

void AssignBytes(const rust::Vec<uint8_t>& bytes, std::string* output) {
  output->assign(reinterpret_cast<const char*>(bytes.data()), bytes.size());
}

void EncodeFrame(std::string_view payload,
                 int masking_key,
                 bool compressed,
                 WebSocketFrameHeader::OpCodeEnum opcode,
                 std::string* output) {
  AssignBytes(frames::encode_frame(AsRustBytes(payload), masking_key,
                                   compressed, static_cast<uint8_t>(opcode)),
              output);
}

}  // anonymous namespace

struct WebSocketEncoder::Decoder {
  explicit Decoder(bool client_frames)
      : state(frames::new_decoder(client_frames)) {}

  rust::Box<frames::FrameDecoder> state;
};

// static
std::unique_ptr<WebSocketEncoder> WebSocketEncoder::CreateServer() {
  return base::WrapUnique(new WebSocketEncoder(FOR_SERVER, nullptr, nullptr));
}

// static
std::unique_ptr<WebSocketEncoder> WebSocketEncoder::CreateServer(
    const std::string& extensions,
    WebSocketDeflateParameters* deflate_parameters) {
  const std::vector<WebSocketExtension> parsed_extensions =
      ParseWebSocketExtensions(extensions);
  if (parsed_extensions.empty()) {
    // Failed to parse Sec-WebSocket-Extensions header. We MUST fail the
    // connection.
    return nullptr;
  }

  for (const auto& extension : parsed_extensions) {
    std::string failure_message;
    WebSocketDeflateParameters offer;
    if (!offer.Initialize(extension, &failure_message) ||
        !offer.IsValidAsRequest(&failure_message)) {
      // We decline unknown / malformed extensions.
      continue;
    }

    WebSocketDeflateParameters response = offer;
    if (offer.is_client_max_window_bits_specified() &&
        !offer.has_client_max_window_bits_value()) {
      // We need to choose one value for the response.
      response.SetClientMaxWindowBits(15);
    }
    DCHECK(response.IsValidAsResponse());
    DCHECK(offer.IsCompatibleWith(response));
    auto deflater = std::make_unique<WebSocketDeflater>(
        response.server_context_take_over_mode());
    auto inflater = std::make_unique<WebSocketInflater>(kInflaterChunkSize,
                                                        kInflaterChunkSize);
    if (!deflater->Initialize(response.PermissiveServerMaxWindowBits()) ||
        !inflater->Initialize(response.PermissiveClientMaxWindowBits())) {
      // For some reason we cannot accept the parameters.
      continue;
    }
    *deflate_parameters = response;
    return base::WrapUnique(new WebSocketEncoder(
        FOR_SERVER, std::move(deflater), std::move(inflater)));
  }

  // We cannot find an acceptable offer.
  return base::WrapUnique(new WebSocketEncoder(FOR_SERVER, nullptr, nullptr));
}

// static
std::unique_ptr<WebSocketEncoder> WebSocketEncoder::CreateClient(
    const std::string& response_extensions) {
  // TODO(yhirano): Add a way to return an error.

  const std::vector<WebSocketExtension> extensions =
      ParseWebSocketExtensions(response_extensions);
  if (extensions.empty()) {
    // Parse error. Note that there are two cases here.
    // 1) There is no Sec-WebSocket-Extensions header.
    // 2) There is a malformed Sec-WebSocketExtensions header.
    // We should return a deflate-disabled encoder for the former case and
    // fail the connection for the latter case.
    return base::WrapUnique(new WebSocketEncoder(FOR_CLIENT, nullptr, nullptr));
  }
  if (extensions.size() != 1) {
    // Only permessage-deflate extension is supported.
    // TODO (yhirano): Fail the connection.
    return base::WrapUnique(new WebSocketEncoder(FOR_CLIENT, nullptr, nullptr));
  }
  const auto& extension = extensions[0];
  WebSocketDeflateParameters params;
  std::string failure_message;
  if (!params.Initialize(extension, &failure_message) ||
      !params.IsValidAsResponse(&failure_message)) {
    // TODO (yhirano): Fail the connection.
    return base::WrapUnique(new WebSocketEncoder(FOR_CLIENT, nullptr, nullptr));
  }

  auto deflater = std::make_unique<WebSocketDeflater>(
      params.client_context_take_over_mode());
  auto inflater = std::make_unique<WebSocketInflater>(kInflaterChunkSize,
                                                      kInflaterChunkSize);
  if (!deflater->Initialize(params.PermissiveClientMaxWindowBits()) ||
      !inflater->Initialize(params.PermissiveServerMaxWindowBits())) {
    // TODO (yhirano): Fail the connection.
    return base::WrapUnique(new WebSocketEncoder(FOR_CLIENT, nullptr, nullptr));
  }

  return base::WrapUnique(new WebSocketEncoder(FOR_CLIENT, std::move(deflater),
                                               std::move(inflater)));
}

WebSocketEncoder::WebSocketEncoder(Type type,
                                   std::unique_ptr<WebSocketDeflater> deflater,
                                   std::unique_ptr<WebSocketInflater> inflater)
    : decoder_(std::make_unique<Decoder>(type == FOR_SERVER)),
      deflater_(std::move(deflater)),
      inflater_(std::move(inflater)) {}

WebSocketEncoder::~WebSocketEncoder() = default;

WebSocketParseResult WebSocketEncoder::DecodeFrame(std::string_view frame,
                                                   int* bytes_consumed,
                                                   std::string* output) {
  auto decoded = decoder_->state->decode_frame(AsRustBytes(frame));
  if (decoded.consumed != 0) {
    *bytes_consumed = static_cast<int>(decoded.consumed);
  }
  if (decoded.result == frames::FrameResult::Final ||
      decoded.result == frames::FrameResult::Ping) {
    AssignBytes(decoded.payload, output);
    if (decoded.inflate && !Inflate(output)) {
      return WebSocketParseResult::FRAME_ERROR;
    }
  }
  return static_cast<WebSocketParseResult>(decoded.result);
}

void WebSocketEncoder::EncodeTextFrame(std::string_view frame,
                                       int masking_key,
                                       std::string* output) {
  std::string compressed;
  constexpr auto op_code = WebSocketFrameHeader::OpCodeEnum::kOpCodeText;
  const bool did_deflate = Deflate(frame, &compressed);
  EncodeFrame(did_deflate ? std::string_view(compressed) : frame, masking_key,
              did_deflate, op_code, output);
}

void WebSocketEncoder::EncodeCloseFrame(std::string_view frame,
                                        int masking_key,
                                        std::string* output) {
  constexpr auto op_code = WebSocketFrameHeader::OpCodeEnum::kOpCodeClose;
  EncodeFrame(frame, masking_key, false, op_code, output);
}

void WebSocketEncoder::EncodePongFrame(std::string_view frame,
                                       int masking_key,
                                       std::string* output) {
  constexpr auto op_code = WebSocketFrameHeader::OpCodeEnum::kOpCodePong;
  EncodeFrame(frame, masking_key, false, op_code, output);
}

bool WebSocketEncoder::Inflate(std::string* message) {
  if (!inflater_) {
    return false;
  }
  if (!inflater_->AddBytes(base::as_byte_span(*message))) {
    return false;
  }
  if (!inflater_->Finish()) {
    return false;
  }

  std::string output;
  while (inflater_->CurrentOutputSize() > 0) {
    scoped_refptr<IOBufferWithSize> chunk =
        inflater_->GetOutput(inflater_->CurrentOutputSize());
    if (!chunk.get()) {
      return false;
    }
    output.append(base::as_string_view(chunk->span()));
  }

  *message = std::move(output);
  return true;
}

bool WebSocketEncoder::Deflate(std::string_view message, std::string* output) {
  if (!deflater_) {
    return false;
  }
  if (!deflater_->AddBytes(base::as_byte_span(message))) {
    deflater_->Finish();
    return false;
  }
  if (!deflater_->Finish()) {
    return false;
  }
  scoped_refptr<IOBufferWithSize> buffer =
      deflater_->GetOutput(deflater_->CurrentOutputSize());
  if (!buffer.get()) {
    return false;
  }
  *output = std::string(base::as_string_view(buffer->span()));
  return true;
}

}  // namespace net
