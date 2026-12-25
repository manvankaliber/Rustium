// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/websockets/websocket_deflate_stream.h"

#include <stdint.h>

#include <string>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span.h"
#include "base/functional/bind.h"
#include "base/functional/callback.h"
#include "base/logging.h"
#include "base/memory/scoped_refptr.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/websockets/websocket_compression.rs.h"
#include "net/websockets/websocket_deflate_parameters.h"
#include "net/websockets/websocket_deflate_predictor.h"
#include "net/websockets/websocket_deflater.h"
#include "net/websockets/websocket_frame.h"
#include "net/websockets/websocket_inflater.h"
#include "net/websockets/websocket_stream.h"

namespace net {
namespace {

namespace compression = websocket_compression;
using compression::InputAction;
using compression::Prediction;
using compression::ReadAction;
using compression::WriteAction;

static_assert(static_cast<int>(Prediction::Deflate) ==
              WebSocketDeflatePredictor::DEFLATE);
static_assert(static_cast<int>(Prediction::Original) ==
              WebSocketDeflatePredictor::DO_NOT_DEFLATE);
static_assert(static_cast<int>(Prediction::Trial) ==
              WebSocketDeflatePredictor::TRY_DEFLATE);

compression::Header Describe(const WebSocketFrameHeader& header) {
  return {.payload_length = header.payload_length,
          .opcode = header.opcode,
          .final_bit = header.final,
          .reserved1 = header.reserved1};
}

template <typename Codec>
bool Feed(Codec& codec, const WebSocketFrame& frame, InputAction action) {
  return (frame.payload.empty() || codec.AddBytes(frame.payload)) &&
         (action != InputAction::Finish || codec.Finish());
}

std::unique_ptr<WebSocketFrame> MakeOutputFrame(
    const WebSocketFrameHeader& source,
    const compression::Header& header,
    scoped_refptr<IOBufferWithSize> data,
    std::vector<scoped_refptr<IOBufferWithSize>>& outputs) {
  auto frame = std::make_unique<WebSocketFrame>(header.opcode);
  frame->header.CopyFrom(source);
  frame->header.opcode = header.opcode;
  frame->header.final = header.final_bit;
  frame->header.reserved1 = header.reserved1;
  frame->header.payload_length = header.payload_length;
  frame->payload = data->span();
  outputs.push_back(std::move(data));
  return frame;
}

}  // namespace

WebSocketDeflateStream::WebSocketDeflateStream(
    std::unique_ptr<WebSocketStream> stream,
    const WebSocketDeflateParameters& params,
    std::unique_ptr<WebSocketDeflatePredictor> predictor)
    : stream_(std::move(stream)),
      deflater_(params.client_context_take_over_mode()),
      inflater_(kChunkSize, kChunkSize),
      compression_(std::make_unique<compression::CompressionState>(
          compression::new_compression_state(kChunkSize))),
      predictor_(std::move(predictor)) {
  DCHECK(stream_);
  DCHECK(params.IsValidAsResponse());
  int client_max_window_bits = 15;
  if (params.is_client_max_window_bits_specified()) {
    DCHECK(params.has_client_max_window_bits_value());
    client_max_window_bits = params.client_max_window_bits();
  }
  deflater_.Initialize(client_max_window_bits);
  inflater_.Initialize(kWindowBits);
}

WebSocketDeflateStream::~WebSocketDeflateStream() = default;

int WebSocketDeflateStream::ReadFrames(
    std::vector<std::unique_ptr<WebSocketFrame>>* frames,
    CompletionOnceCallback callback) {
  CHECK(frames->empty());
  read_callback_ = std::move(callback);
  inflater_outputs_.clear();
  return InflateAndReadIfNecessary(frames);
}

int WebSocketDeflateStream::WriteFrames(
    std::vector<std::unique_ptr<WebSocketFrame>>* frames,
    CompletionOnceCallback callback) {
  deflater_outputs_.clear();
  int result = Deflate(frames);
  if (result != OK) {
    return result;
  }
  if (frames->empty()) {
    return OK;
  }
  return stream_->WriteFrames(frames, std::move(callback));
}

void WebSocketDeflateStream::Close() {
  inflating_frame_.reset();
  pending_input_frames_.clear();
  stream_->Close();
}

std::string WebSocketDeflateStream::GetSubProtocol() const {
  return stream_->GetSubProtocol();
}

std::string WebSocketDeflateStream::GetExtensions() const {
  return stream_->GetExtensions();
}

const NetLogWithSource& WebSocketDeflateStream::GetNetLogWithSource() const {
  return stream_->GetNetLogWithSource();
}

void WebSocketDeflateStream::OnReadComplete(
    std::vector<std::unique_ptr<WebSocketFrame>>* frames,
    int result) {
  if (result != OK) {
    frames->clear();
    std::move(read_callback_).Run(result);
    return;
  }

  int r = InflateAndReadIfNecessary(frames);
  if (r != ERR_IO_PENDING) {
    std::move(read_callback_).Run(r);
  }
}

int WebSocketDeflateStream::Deflate(
    std::vector<std::unique_ptr<WebSocketFrame>>* frames) {
  std::vector<std::unique_ptr<WebSocketFrame>> output;
  for (size_t i = 0; i < frames->size(); ++i) {
    auto& frame = (*frames)[i];
    const auto header = Describe(frame->header);
    const bool last = i + 1 == frames->size();
    auto action = compression::write_input(*compression_, header, i, last,
                                           Prediction::Unknown);
    if (action == InputAction::Predict) {
      const auto prediction =
          static_cast<Prediction>(predictor_->Predict(*frames, i));
      action =
          compression::write_input(*compression_, header, i, last, prediction);
    }
    if (action == InputAction::ProtocolError) {
      return ERR_WS_PROTOCOL_ERROR;
    }
    if (action == InputAction::Pass) {
      output.push_back(std::move(frame));
      continue;
    }
    predictor_->RecordInputDataFrame(frame.get());
    if (action == InputAction::Original) {
      predictor_->RecordWrittenDataFrame(frame.get());
      output.push_back(std::move(frame));
      continue;
    }
    if (!Feed(deflater_, *frame, action)) {
      return ERR_WS_PROTOCOL_ERROR;
    }

    const auto step = compression::write_output(
        *compression_, header.final_bit, i, deflater_.CurrentOutputSize());
    if (step.action == WriteAction::Hold) {
      continue;
    }
    if (step.action == WriteAction::Drop) {
      frame.reset();
      continue;
    }
    auto data =
        deflater_.GetOutput(static_cast<size_t>(step.header.payload_length));
    if (!data) {
      return ERR_WS_PROTOCOL_ERROR;
    }
    if (step.action == WriteAction::Emit) {
      auto compressed =
          MakeOutputFrame((*frames)[step.first_frame]->header, step.header,
                          std::move(data), deflater_outputs_);
      predictor_->RecordWrittenDataFrame(compressed.get());
      output.push_back(std::move(compressed));
    }
    // Original trial frames stayed in the input vector. Any intervening
    // control frames have already been moved to the output.
    for (size_t j = step.first_frame; j <= i; ++j) {
      auto& original = (*frames)[j];
      if (step.action == WriteAction::EmitOriginals && original) {
        predictor_->RecordWrittenDataFrame(original.get());
        output.push_back(std::move(original));
      } else {
        original.reset();
      }
    }
  }
  frames->swap(output);
  return OK;
}

int WebSocketDeflateStream::Inflate(
    std::vector<std::unique_ptr<WebSocketFrame>>* frames) {
  for (auto& frame : *frames) {
    pending_input_frames_.push_back(std::move(frame));
  }
  frames->clear();

  size_t batch_bytes = 0;
  while (inflating_frame_ || !pending_input_frames_.empty()) {
    auto frame = std::move(inflating_frame_);
    if (!frame) {
      frame = std::move(pending_input_frames_.front());
      pending_input_frames_.pop_front();
      DVLOG(3) << "Input frame: opcode=" << frame->header.opcode
               << " final=" << frame->header.final
               << " reserved1=" << frame->header.reserved1
               << " payload_length=" << frame->header.payload_length;
      const auto action =
          compression::read_input(*compression_, Describe(frame->header));
      if (action == InputAction::Pass) {
        frames->push_back(std::move(frame));
        continue;
      }
      if (action == InputAction::ProtocolError) {
        DVLOG(1) << "WebSocket protocol error. "
                 << "Receiving a non-first frame with RSV1 flag set.";
        return ERR_WS_PROTOCOL_ERROR;
      }
      if (!Feed(inflater_, *frame, action)) {
        return ERR_WS_PROTOCOL_ERROR;
      }
    }

    scoped_refptr<IOBufferWithSize> data;
    for (;;) {
      const auto step = compression::read_output(
          *compression_, frame->header.final, inflater_.CurrentOutputSize(),
          data != nullptr, data ? data->span().size() : 0, batch_bytes);
      if (data) {
        DVLOG(3) << "Inflated frame: opcode=" << step.header.opcode
                 << " final=" << step.header.final_bit
                 << " reserved1=" << step.header.reserved1
                 << " payload_length=" << step.header.payload_length;
        frames->push_back(MakeOutputFrame(frame->header, step.header,
                                          std::move(data), inflater_outputs_));
      }
      if (step.action == ReadAction::Advance) {
        break;
      }
      if (step.action == ReadAction::Suspend) {
        // The codec owns any unconsumed input. Keep the header for the next
        // read, which resumes here before touching the underlying stream.
        frame->payload = base::span<const uint8_t>();
        inflating_frame_ = std::move(frame);
        return OK;
      }
      if (step.action == ReadAction::Return) {
        return OK;
      }
      data = inflater_.GetOutput(step.drain_size);
      if (!data) {
        return ERR_WS_PROTOCOL_ERROR;
      }
    }
  }
  return frames->empty() ? ERR_IO_PENDING : OK;
}

int WebSocketDeflateStream::InflateAndReadIfNecessary(
    std::vector<std::unique_ptr<WebSocketFrame>>* frames) {
  int result = Inflate(frames);
  while (result == ERR_IO_PENDING) {
    CHECK(frames->empty());
    // Reading from `stream_` invalidates the payloads of any frames we are
    // still holding, so this must only happen once they are all consumed.
    CHECK(!inflating_frame_);
    CHECK(pending_input_frames_.empty());

    result = stream_->ReadFrames(
        frames,
        base::BindOnce(&WebSocketDeflateStream::OnReadComplete,
                       base::Unretained(this), base::Unretained(frames)));
    if (result < 0) {
      break;
    }
    CHECK_EQ(OK, result);
    CHECK(!frames->empty());

    result = Inflate(frames);
  }
  if (result < 0) {
    frames->clear();
    inflating_frame_.reset();
    pending_input_frames_.clear();
  }
  return result;
}

}  // namespace net
