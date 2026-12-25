// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/filter/gzip_source_stream.h"

#include <stdint.h>

#include <array>
#include <memory>
#include <string>
#include <utility>

#include "base/check_op.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/memory/ptr_util.h"
#include "base/memory/ref_counted.h"
#include "base/notreached.h"
#include "base/numerics/checked_math.h"
#include "net/base/io_buffer.h"
#include "net/filter/content_decoder.rs.h"
#include "net/filter/source_stream_type.h"
#include "third_party/zlib/zlib.h"

namespace net {

namespace {

const char kDeflate[] = "DEFLATE";
const char kGzip[] = "GZIP";

}  // namespace

GzipSourceStream::~GzipSourceStream() {
  if (zlib_stream_) {
    inflateEnd(zlib_stream_.get());
  }
}

std::unique_ptr<GzipSourceStream> GzipSourceStream::Create(
    std::unique_ptr<SourceStream> upstream,
    SourceStreamType type) {
  DCHECK(type == SourceStreamType::kGzip || type == SourceStreamType::kDeflate);
  auto source =
      base::WrapUnique(new GzipSourceStream(std::move(upstream), type));

  if (!source->Init()) {
    return nullptr;
  }
  return source;
}

GzipSourceStream::GzipSourceStream(std::unique_ptr<SourceStream> upstream,
                                   SourceStreamType type)
    : FilterSourceStream(type, std::move(upstream)),
      decoder_(
          content_decoder::new_decoder(type == SourceStreamType::kDeflate)) {}

bool GzipSourceStream::Init() {
  zlib_stream_ = std::make_unique<z_stream>();
  *zlib_stream_ = {};

  int ret;
  if (type() == SourceStreamType::kGzip) {
    ret = inflateInit2(zlib_stream_.get(), -MAX_WBITS);
  } else {
    ret = inflateInit(zlib_stream_.get());
  }
  DCHECK_NE(Z_VERSION_ERROR, ret);
  return ret == Z_OK;
}

std::string GzipSourceStream::GetTypeAsString() const {
  switch (type()) {
    case SourceStreamType::kGzip:
      return kGzip;
    case SourceStreamType::kDeflate:
      return kDeflate;
    default:
      NOTREACHED();
  }
}

base::expected<size_t, Error> GzipSourceStream::FilterData(
    IOBuffer* output_buffer,
    size_t output_buffer_size,
    IOBuffer* input_buffer,
    size_t input_buffer_size,
    size_t* consumed_bytes,
    bool upstream_end_reached) {
  using content_decoder::Action;
  *consumed_bytes = 0;
  auto input = input_buffer->first(input_buffer_size);
  size_t produced = 0;
  while (!input.empty() && produced < output_buffer_size) {
    const auto step = decoder_->prepare(base::SpanToRustSlice(input));
    if (step.action == Action::Invalid) {
      return base::unexpected(ERR_CONTENT_DECODING_FAILED);
    }
    if (step.action == Action::Skip) {
      input = input.subspan(step.consumed);
      continue;
    }

    const bool replay = step.action == Action::Replay;
    // inflate never writes its input. The prefix borrow ends before Rust
    // advances or frees it. A replay consumes no bytes from the current input.
    size_t available;
    if (replay) {
      const auto bytes = decoder_->replay_bytes();
      zlib_stream_->next_in = const_cast<Bytef*>(bytes.data());
      available = bytes.size();
    } else {
      zlib_stream_->next_in = input.data();
      available = input.size();
    }
    zlib_stream_->avail_in = available;
    zlib_stream_->next_out = reinterpret_cast<Bytef*>(output_buffer->data());
    zlib_stream_->avail_out = output_buffer_size;
    const int result = inflate(zlib_stream_.get(), Z_NO_FLUSH);
    zlib_stream_->next_in = nullptr;
    if (result != Z_OK && result != Z_STREAM_END) {
      if (!decoder_->retry_raw() || !InsertZlibHeader()) {
        return base::unexpected(ERR_CONTENT_DECODING_FAILED);
      }
      continue;
    }
    const size_t used = available - zlib_stream_->avail_in;
    produced = output_buffer_size - zlib_stream_->avail_out;
    decoder_->inflated(base::SpanToRustSlice(input), used, produced,
                       result == Z_STREAM_END);
    if (!replay) {
      input = input.subspan(used);
    } else if (produced != 0) {
      return produced;
    }
    // Never overwrite partial output. A completed stream may still consume
    // its footer without producing additional bytes.
    if (produced != 0 && result != Z_STREAM_END) {
      break;
    }
  }
  *consumed_bytes = input_buffer_size - input.size();
  return produced;
}

bool GzipSourceStream::InsertZlibHeader() {
  auto dummy_header = std::to_array<char>({0x78, 0x01});
  std::array<char, 4> dummy_output;

  inflateReset(zlib_stream_.get());
  zlib_stream_.get()->next_in = reinterpret_cast<Bytef*>(&dummy_header[0]);
  zlib_stream_.get()->avail_in = sizeof(dummy_header);
  zlib_stream_.get()->next_out = reinterpret_cast<Bytef*>(&dummy_output[0]);
  zlib_stream_.get()->avail_out = sizeof(dummy_output);

  int ret = inflate(zlib_stream_.get(), Z_NO_FLUSH);
  return ret == Z_OK;
}

}  // namespace net
