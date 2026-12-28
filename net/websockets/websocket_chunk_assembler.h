// Copyright 2024 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_WEBSOCKETS_WEBSOCKET_CHUNK_ASSEMBLER_H_
#define NET_WEBSOCKETS_WEBSOCKET_CHUNK_ASSEMBLER_H_

#include <memory>

#include "base/types/expected.h"
#include "net/base/net_errors.h"
#include "net/websockets/websocket_frame.h"

namespace net {

class NET_EXPORT WebSocketChunkAssembler final {
 public:
  WebSocketChunkAssembler();
  ~WebSocketChunkAssembler();

  // Resets the current state of the assembler.
  void Reset();

  // Processes a WebSocket frame chunk and assembles it into a complete frame.
  // Returns either the assembled frame or an error code.
  base::expected<std::unique_ptr<WebSocketFrame>, net::Error> HandleChunk(
      std::unique_ptr<WebSocketFrameChunk> chunk);

 private:
  struct Impl;
  std::unique_ptr<Impl> impl_;
};

}  // namespace net

#endif  // NET_WEBSOCKETS_WEBSOCKET_CHUNK_ASSEMBLER_H_
