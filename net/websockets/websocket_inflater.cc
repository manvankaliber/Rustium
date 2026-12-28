// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/websockets/websocket_inflater.h"

#include <string.h>

#include <algorithm>
#include <vector>

#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/numerics/checked_math.h"
#include "net/base/io_buffer.h"
#include "net/websockets/websocket_inflater_state.rs.h"
#include "third_party/zlib/zlib.h"

namespace net {

namespace {

class ShrinkableIOBufferWithSize : public IOBufferWithSize {
 public:
  explicit ShrinkableIOBufferWithSize(size_t size) : IOBufferWithSize(size) {}

  void Shrink(int new_size) {
    // The `checked_cast` addresses the < 0 case.
    CHECK_LE(new_size, size());
    SetSpan(first(base::checked_cast<size_t>(new_size)));
  }

 private:
  ~ShrinkableIOBufferWithSize() override = default;
};

}  // namespace

struct WebSocketInflater::RustState {
  RustState(size_t input_capacity, size_t output_capacity)
      : input(websocket_inflater::new_input(input_capacity)),
        output(websocket_inflater::new_output(output_capacity)) {}
  rust::Box<websocket_inflater::Input> input;
  rust::Box<websocket_inflater::Output> output;
};

WebSocketInflater::WebSocketInflater()
    : state_(std::make_unique<RustState>(kDefaultInputIOBufferCapacity,
                                         kDefaultBufferCapacity)) {}

WebSocketInflater::WebSocketInflater(size_t input_queue_capacity,
                                     size_t output_buffer_capacity)
    : state_(std::make_unique<RustState>(input_queue_capacity,
                                         output_buffer_capacity)) {
  DCHECK_GT(input_queue_capacity, 0u);
  DCHECK_GT(output_buffer_capacity, 0u);
}

size_t WebSocketInflater::CurrentOutputSize() const {
  return state_->output->size();
}

bool WebSocketInflater::Initialize(int window_bits) {
  DCHECK_LE(8, window_bits);
  DCHECK_GE(15, window_bits);
  stream_ = std::make_unique<z_stream>();
  *stream_ = z_stream{};
  int result = inflateInit2(stream_.get(), -window_bits);
  if (result != Z_OK) {
    inflateEnd(stream_.get());
    stream_.reset();
    return false;
  }
  return true;
}

WebSocketInflater::~WebSocketInflater() {
  if (stream_) {
    inflateEnd(stream_.get());
    stream_.reset();
  }
}

bool WebSocketInflater::AddBytes(base::span<const uint8_t> data) {
  if (data.empty()) {
    return true;
  }

  if (!state_->input->empty()) {
    // choked
    state_->input->push(base::SpanToRustSlice(data));
    return true;
  }

  int result = InflateWithFlush(data);
  if (stream_->avail_in > 0) {
    state_->input->push(base::SpanToRustSlice(data.last(stream_->avail_in)));
  }

  return result == Z_OK || result == Z_BUF_ERROR;
}

bool WebSocketInflater::Finish() {
  auto tail = websocket_inflater::finish_tail();
  return AddBytes(base::span<const uint8_t>(tail));
}

scoped_refptr<IOBufferWithSize> WebSocketInflater::GetOutput(size_t size) {
  auto buffer = base::MakeRefCounted<ShrinkableIOBufferWithSize>(size);
  size_t num_bytes_copied = 0;

  while (num_bytes_copied < size && state_->output->size() > 0) {
    size_t num_bytes_to_copy =
        std::min(state_->output->size(), size - num_bytes_copied);
    auto destination =
        buffer->span().subspan(num_bytes_copied, num_bytes_to_copy);
    state_->output->read(rust::Slice<uint8_t>(destination));
    num_bytes_copied += num_bytes_to_copy;
    int result = InflateChokedInput();
    if (result != Z_OK && result != Z_BUF_ERROR)
      return nullptr;
  }
  buffer->Shrink(num_bytes_copied);
  return buffer;
}

int WebSocketInflater::InflateWithFlush(base::span<const uint8_t> next_in) {
  int result = Inflate(next_in, Z_NO_FLUSH);
  if (result != Z_OK && result != Z_BUF_ERROR) {
    return result;
  }

  if (CurrentOutputSize() > 0) {
    return result;
  }
  // CurrentOutputSize() == 0 means there is no data to be output,
  // so we should make sure it by using Z_SYNC_FLUSH.
  return InflateExistingInput(Z_SYNC_FLUSH);
}

int WebSocketInflater::Inflate(base::span<const uint8_t> next_in, int flush) {
  stream_->next_in = reinterpret_cast<Bytef*>(
      const_cast<char*>(base::as_chars(next_in).data()));
  stream_->avail_in = next_in.size();
  return InflateExistingInput(flush);
}

int WebSocketInflater::InflateExistingInput(int flush) {
  int result = Z_BUF_ERROR;
  do {
    size_t produced;
    {
      // zlib may use this writable tail only during inflate(). Drop the Rust
      // slice before mutating the output ring or calling any other method.
      auto tail = state_->output->tail();
      if (tail.empty()) {
        break;
      }
      const size_t tail_size = tail.size();
      stream_->next_out = reinterpret_cast<Bytef*>(tail.data());
      stream_->avail_out = tail_size;
      result = inflate(stream_.get(), flush);
      produced = tail_size - stream_->avail_out;
    }
    state_->output->advance_tail(produced);
    if (result == Z_STREAM_END) {
      // Received a block with BFINAL set to 1. Reset the decompression state.
      result = inflateReset(stream_.get());
    } else if (produced == 0) {
      break;
    }
  } while (result == Z_OK || result == Z_BUF_ERROR);
  return result;
}

int WebSocketInflater::InflateChokedInput() {
  if (state_->input->empty()) {
    return InflateWithFlush({});
  }

  int result = Z_BUF_ERROR;
  while (!state_->input->empty()) {
    size_t available;
    {
      // The input and output buffers are separate Rust allocations. The input
      // remains immobile until inflate returns and this slice is dropped.
      auto top = state_->input->top();
      available = top.size();
      result = InflateWithFlush(base::span<const uint8_t>(top));
    }
    state_->input->consume(available - stream_->avail_in);
    if (result != Z_OK && result != Z_BUF_ERROR)
      return result;
    if (stream_->avail_in > 0) {
      break;
    }
  }
  return result;
}

}  // namespace net
