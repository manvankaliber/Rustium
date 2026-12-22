// Copyright 2024 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/websockets/websocket_chunk_assembler.h"

#include "base/containers/span.h"
#include "net/websockets/websocket_assembly.rs.h"

namespace net {

struct WebSocketChunkAssembler::Impl {
  rust::Box<websocket_assembly::Assembler> assembler =
      websocket_assembly::new_assembler();
};

WebSocketChunkAssembler::WebSocketChunkAssembler()
    : impl_(std::make_unique<Impl>()) {}

WebSocketChunkAssembler::~WebSocketChunkAssembler() = default;

void WebSocketChunkAssembler::Reset() {
  impl_->assembler->reset();
}

base::expected<std::unique_ptr<WebSocketFrame>, net::Error>
WebSocketChunkAssembler::HandleChunk(
    std::unique_ptr<WebSocketFrameChunk> chunk) {
  websocket_assembly::Header header{};
  if (chunk->header) {
    const auto& input = *chunk->header;
    header = {.payload_length = input.payload_length,
              .opcode = input.opcode,
              .final_bit = input.final,
              .reserved1 = input.reserved1,
              .reserved2 = input.reserved2,
              .reserved3 = input.reserved3,
              .masked = input.masked,
              .masking_key = input.masking_key.key};
  }

  auto payload = base::as_writable_bytes(chunk->payload);
  // The parser's chunk spans refer to the stream's read buffer.
  base::span<const uint8_t> frame_payload = payload;
  auto& assembler = *impl_->assembler;
  switch (assembler.handle_chunk(chunk->header != nullptr, chunk->final_chunk,
                                 header, rust::Slice<uint8_t>(payload))) {
    case websocket_assembly::Outcome::Pending:
      return base::unexpected(ERR_IO_PENDING);
    case websocket_assembly::Outcome::ProtocolError:
      return base::unexpected(ERR_WS_PROTOCOL_ERROR);
    case websocket_assembly::Outcome::ChunkPayload:
      break;
    case websocket_assembly::Outcome::BufferedPayload: {
      // The completed control payload is valid until the next assembly
      // operation. WebSocketBasicStream copies it before handling more chunks.
      auto buffered = assembler.buffered_payload();
      // Avoid exposing Rust's sentinel pointer for an empty slice.
      frame_payload = buffered.empty() ? base::span<const uint8_t>()
                                       : base::span<const uint8_t>(buffered);
      break;
    }
  }

  auto frame = std::make_unique<WebSocketFrame>(header.opcode);
  frame->payload = frame_payload;
  frame->header.final = header.final_bit;
  frame->header.reserved1 = header.reserved1;
  frame->header.reserved2 = header.reserved2;
  frame->header.reserved3 = header.reserved3;
  frame->header.masked = header.masked;
  frame->header.masking_key.key = header.masking_key;
  frame->header.payload_length = header.payload_length;
  return frame;
}

}  // namespace net
