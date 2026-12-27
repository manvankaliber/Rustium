// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_stream_parser.h"

#include <memory>
#include <string_view>
#include <utility>

#include "base/byte_size.h"
#include "base/check.h"
#include "base/compiler_specific.h"
#include "base/containers/span.h"
#include "base/containers/span_writer.h"
#include "base/functional/bind.h"
#include "base/logging.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/raw_span.h"
#include "base/numerics/safe_conversions.h"
#include "base/strings/strcat.h"
#include "base/strings/string_tokenizer.h"
#include "base/strings/string_view_util.h"
#include "base/time/time.h"
#include "base/values.h"
#include "net/base/features.h"
#include "net/base/io_buffer.h"
#include "net/base/ip_endpoint.h"
#include "net/base/upload_data_stream.h"
#include "net/http/http_chunked_decoder.h"
#include "net/http/http_connection_info.h"
#include "net/http/http_framing.rs.h"
#include "net/http/http_log_util.h"
#include "net/http/http_request_headers.h"
#include "net/http/http_response_headers.h"
#include "net/http/http_response_info.h"
#include "net/http/http_status_code.h"
#include "net/http/http_stream_state.rs.h"
#include "net/http/http_util.h"
#include "net/log/net_log_event_type.h"
#include "net/socket/ssl_client_socket.h"
#include "net/socket/stream_socket.h"
#include "net/ssl/ssl_cert_request_info.h"
#include "net/ssl/ssl_info.h"
#include "url/gurl.h"
#include "url/url_canon.h"

namespace net {

namespace {

const uint64_t kMaxMergedHeaderAndBodySize = 1400;
const size_t kRequestBodyBufferSize = 1 << 14;  // 16KB

std::string GetResponseHeaderLines(const HttpResponseHeaders& headers) {
  std::string cr_separated_headers;
  base::StringTokenizer tokenizer(headers.raw_headers(), std::string(1, '\0'));
  while (tokenizer.GetNext()) {
    base::StrAppend(&cr_separated_headers, {tokenizer.token_piece(), "\n"});
  }
  return cr_separated_headers;
}

base::DictValue NetLogSendRequestBodyParams(uint64_t length,
                                            bool is_chunked,
                                            bool did_merge) {
  base::DictValue dict;
  dict.Set("length", static_cast<int>(length));
  dict.Set("is_chunked", is_chunked);
  dict.Set("did_merge", did_merge);
  return dict;
}

void NetLogSendRequestBody(const NetLogWithSource& net_log,
                           uint64_t length,
                           bool is_chunked,
                           bool did_merge) {
  net_log.AddEvent(NetLogEventType::HTTP_TRANSACTION_SEND_REQUEST_BODY, [&] {
    return NetLogSendRequestBodyParams(length, is_chunked, did_merge);
  });
}

// Returns true if |error_code| is an error for which we give the server a
// chance to send a body containing error information, if the error was received
// while trying to upload a request body.
bool ShouldTryReadingOnUploadError(int error_code) {
  return (error_code == ERR_CONNECTION_RESET);
}

}  // namespace

// Similar to DrainableIOBuffer(), but this version comes with its own
// storage. The motivation is to avoid repeated allocations of
// DrainableIOBuffer.
//
// Tracks both bytes written to the buffer (`bytes_written_`) and bytes
// subsequently consumed and sent over the network (`bytes_consumed_`). The way
// this class is used is that it's populated with some data, which updates
// `bytes_written_`, and then that data is consumed until `bytes_consumed_`
// matches `bytes_written_`, which while point both values are cleared and the
// process repeats. The IOBuffer's accessors always reflects the offset of
// `bytes_consumed_` relative to the underlying buffer, and extends to the
// end of the full buffer.
//
// Example:
//
// scoped_refptr<SeekableIOBuffer> buf =
//     base::MakeRefCounted<SeekableIOBuffer>(1024);
// // capacity() == 1024. size() == BytesRemaining() == BytesConsumed() == 0.
// // data() points to the beginning of the buffer.
//
// // Read() takes an IOBuffer.
// int bytes_read = some_reader->Read(buf, buf->capacity());
// buf->DidAppend(bytes_read);
// // size() == BytesRemaining() == bytes_read. data() is unaffected.
//
// while (buf->BytesRemaining() > 0) {
//   // Write() takes an IOBuffer. If it takes const char*, we could
///  // simply use the regular IOBuffer like buf->data() + offset.
//   int bytes_written = Write(buf, buf->BytesRemaining());
//   buf->DidConsume(bytes_written);
// }
// // BytesRemaining() == 0. BytesConsumed() == size().
// // data() points to the end of the consumed bytes (exclusive).
//
// // If you want to reuse the buffer, be sure to clear the buffer.
// buf->Clear();
// // size() == BytesRemaining() == BytesConsumed() == 0.
// // data() points to the beginning of the buffer.
//
class HttpStreamParser::SeekableIOBuffer : public IOBufferWithSize {
 public:
  explicit SeekableIOBuffer(int capacity)
      : IOBufferWithSize(capacity),
        full_span_(span()),
        state_(http_stream_state::new_upload_buffer()) {}

  // DidConsume() changes the |data_| pointer so that |data_| always points
  // to the first unconsumed byte.
  void DidConsume(int bytes) { SetOffset(state_->consumed() + bytes); }

  // Returns the number of unconsumed bytes.
  int BytesRemaining() const { return state_->remaining(); }

  // Seeks to an arbitrary point in the buffer. The notion of bytes consumed
  // and remaining are updated appropriately.
  void SetOffset(int bytes) {
    CHECK_LE(bytes, state_->written());
    state_->set_offset(bytes);
    SetSpan(full_span_.subspan(base::checked_cast<size_t>(bytes)));
  }

  // Called after data is added to the buffer. Adds |bytes| added to
  // |size_|. data() is unaffected.
  void DidAppend(int bytes) {
    CHECK_GE(bytes, 0);
    CHECK_GE(state_->written() + bytes, 0);
    CHECK_LE(state_->written() + bytes, capacity());
    state_->append(bytes);
  }

  // Changes the logical size to 0, and the offset to 0.
  void Clear() {
    state_->clear();
    SetOffset(0);
  }

  // Returns the capacity of the buffer. The capacity is the size used when
  // the object is created.
  int capacity() const { return full_span_.size(); }

 private:
  // No need to do anything here. The IOBufferWithSize parent class owned the
  // underlying buffer, and takes care of freeing it.
  ~SeekableIOBuffer() override = default;

  const base::raw_span<uint8_t> full_span_;
  rust::Box<http_stream_state::UploadBuffer> state_;
};

// 2 CRLFs + max of 8 hex chars.
const size_t HttpStreamParser::kChunkHeaderFooterSize = 12;

struct HttpStreamParser::RustState {
  rust::Box<http_stream_state::Machine> machine =
      http_stream_state::new_machine();
};

HttpStreamParser::State HttpStreamParser::io_state() const {
  static_assert(OK == 0 && sizeof(int) == sizeof(int32_t));
  static_assert(STATE_NONE == 0 && STATE_SEND_HEADERS == 1 &&
                STATE_SEND_HEADERS_COMPLETE == 2 && STATE_SEND_BODY == 3 &&
                STATE_SEND_BODY_COMPLETE == 4 &&
                STATE_SEND_REQUEST_READ_BODY_COMPLETE == 5 &&
                STATE_SEND_REQUEST_COMPLETE == 6 && STATE_READ_HEADERS == 7 &&
                STATE_READ_HEADERS_COMPLETE == 8 && STATE_READ_BODY == 9 &&
                STATE_READ_BODY_COMPLETE == 10 && STATE_DONE == 11);
  return static_cast<State>(rust_state_->machine->state());
}
void HttpStreamParser::SetIOState(State state) {
  rust_state_->machine->set_state(static_cast<uint8_t>(state));
}
HttpStreamParser::State HttpStreamParser::TakeIOState() {
  return static_cast<State>(rust_state_->machine->take_state());
}

HttpStreamParser::HttpStreamParser(StreamSocket* stream_socket,
                                   bool connection_is_reused,
                                   const GURL& url,
                                   const std::string& method,
                                   UploadDataStream* upload_data_stream,
                                   GrowableIOBuffer* read_buffer,
                                   const NetLogWithSource& net_log)
    : rust_state_(std::make_unique<RustState>()),
      url_(url),
      method_(method),
      upload_data_stream_(upload_data_stream),
      read_buf_(read_buffer),
      response_header_start_offset_(std::string::npos),
      stream_socket_(stream_socket),
      connection_is_reused_(connection_is_reused),
      net_log_(net_log),
      truncate_to_content_length_enabled_(base::FeatureList::IsEnabled(
          features::kTruncateBodyToContentLength)) {
  io_callback_ = base::BindRepeating(&HttpStreamParser::OnIOComplete,
                                     weak_ptr_factory_.GetWeakPtr());
}

HttpStreamParser::~HttpStreamParser() = default;

int HttpStreamParser::SendRequest(
    const std::string& request_line,
    const HttpRequestHeaders& headers,
    const NetworkTrafficAnnotationTag& traffic_annotation,
    HttpResponseInfo* response,
    CompletionOnceCallback callback) {
  DCHECK_EQ(STATE_NONE, io_state());
  DCHECK(callback_.is_null());
  DCHECK(!callback.is_null());
  DCHECK(response);

  NetLogRequestHeaders(net_log_,
                       NetLogEventType::HTTP_TRANSACTION_SEND_REQUEST_HEADERS,
                       request_line, &headers);

  DVLOG(1) << __func__ << "() request_line = \"" << request_line << "\""
           << " headers = \"" << headers.ToString() << "\"";
  traffic_annotation_ = MutableNetworkTrafficAnnotationTag(traffic_annotation);
  response_ = response;

  // Put the peer's IP address and port into the response.
  IPEndPoint ip_endpoint;
  int result = stream_socket_->GetPeerAddress(&ip_endpoint);
  if (result != OK) {
    return result;
  }
  response_->remote_endpoint = ip_endpoint;

  std::string request = request_line + headers.ToString();
  request_headers_length_ = request.size();

  if (upload_data_stream_) {
    request_body_send_buf_ =
        base::MakeRefCounted<SeekableIOBuffer>(kRequestBodyBufferSize);
    if (upload_data_stream_->is_chunked()) {
      // Read buffer is adjusted to guarantee that |request_body_send_buf_| is
      // large enough to hold the encoded chunk.
      request_body_read_buf_ = base::MakeRefCounted<SeekableIOBuffer>(
          kRequestBodyBufferSize - kChunkHeaderFooterSize);
    } else {
      // No need to encode request body, just send the raw data.
      request_body_read_buf_ = request_body_send_buf_;
    }
  }

  SetIOState(STATE_SEND_HEADERS);

  // If we have a small request body, then we'll merge with the headers into a
  // single write.
  bool did_merge = false;
  if (ShouldMergeRequestHeadersAndBody(request, upload_data_stream_)) {
    int merged_size =
        static_cast<int>(request_headers_length_ + upload_data_stream_->size());
    auto merged_request_headers_and_body =
        base::MakeRefCounted<IOBufferWithSize>(merged_size);
    // We'll repurpose |request_headers_| to store the merged headers and
    // body.
    request_headers_ = base::MakeRefCounted<DrainableIOBuffer>(
        merged_request_headers_and_body, merged_size);

    request_headers_->span().copy_prefix_from(base::as_byte_span(request));
    // Size of IOBuffers always fits within an int, so if `request` can't fit
    // within an int, the above copy_prefix_from() would have triggered a CHECK.
    request_headers_->DidConsume(static_cast<int>(request.size()));

    while (!upload_data_stream_->IsEOF()) {
      int remaining = request_headers_->BytesRemaining();
      CHECK_GT(remaining, 0);
      int consumed = upload_data_stream_->Read(
          request_headers_.get(), remaining, CompletionOnceCallback());
      // Read() must succeed synchronously if not chunked and in memory.
      CHECK_GT(consumed, 0);
      request_headers_->DidConsume(consumed);
    }
    CHECK_EQ(request_headers_->BytesRemaining(), 0);
    // Reset the offset, so the buffer can be read from the beginning.
    request_headers_->SetOffset(0);
    did_merge = true;

    NetLogSendRequestBody(net_log_, upload_data_stream_->size(),
                          false, /* not chunked */
                          true /* merged */);
  }

  if (!did_merge) {
    // If we didn't merge the body with the headers, then |request_headers_|
    // contains just the HTTP headers.
    size_t request_size = request.size();
    scoped_refptr<StringIOBuffer> headers_io_buf =
        base::MakeRefCounted<StringIOBuffer>(std::move(request));
    request_headers_ = base::MakeRefCounted<DrainableIOBuffer>(
        std::move(headers_io_buf), request_size);
  }

  result = DoLoop(OK);
  if (result == ERR_IO_PENDING) {
    callback_ = std::move(callback);
  }

  return result > 0 ? OK : result;
}

int HttpStreamParser::ConfirmHandshake(CompletionOnceCallback callback) {
  int ret = stream_socket_->ConfirmHandshake(
      base::BindOnce(&HttpStreamParser::RunConfirmHandshakeCallback,
                     weak_ptr_factory_.GetWeakPtr()));
  if (ret == ERR_IO_PENDING) {
    confirm_handshake_callback_ = std::move(callback);
  }
  return ret;
}

int HttpStreamParser::ReadResponseHeaders(CompletionOnceCallback callback) {
  DCHECK(io_state() == STATE_NONE || io_state() == STATE_DONE);
  DCHECK(callback_.is_null());
  DCHECK(!callback.is_null());
  DCHECK_EQ(0u, read_buf_unused_offset_);
  DCHECK(SendRequestBuffersEmpty());

  // This function can be called with io_state() == STATE_DONE if the
  // connection is closed after seeing just a 1xx response code.
  if (!rust_state_->machine->begin_headers(false)) {
    return ERR_CONNECTION_CLOSED;
  }

  int result = OK;

  if (read_buf_->offset() > 0) {
    // Simulate the state where the data was just read from the socket.
    result = read_buf_->offset();
    read_buf_->set_offset(0);
  }
  if (result > 0) {
    SetIOState(STATE_READ_HEADERS_COMPLETE);
  }

  result = DoLoop(result);
  if (result == ERR_IO_PENDING) {
    callback_ = std::move(callback);
  }

  return result > 0 ? OK : result;
}

int HttpStreamParser::ReadResponseBody(IOBuffer* buf,
                                       int buf_len,
                                       CompletionOnceCallback callback) {
  DCHECK(io_state() == STATE_NONE || io_state() == STATE_DONE);
  DCHECK(callback_.is_null());
  DCHECK(!callback.is_null());
  DCHECK_LE(buf_len, kMaxBufSize);
  DCHECK(SendRequestBuffersEmpty());
  // Added to investigate crbug.com/499663.
  CHECK(buf);

  if (io_state() == STATE_DONE) {
    return OK;
  }

  user_read_buf_ = buf;
  user_read_buf_len_ = base::checked_cast<size_t>(buf_len);
  rust_state_->machine->begin_body();

  int result = DoLoop(OK);
  if (result == ERR_IO_PENDING) {
    callback_ = std::move(callback);
  }

  return result;
}

void HttpStreamParser::OnIOComplete(int result) {
  result = DoLoop(result);

  // The client callback can do anything, including destroying this class,
  // so any pending callback must be issued after everything else is done.
  if (result != ERR_IO_PENDING && !callback_.is_null()) {
    std::move(callback_).Run(result);
  }
}

int HttpStreamParser::DoLoop(int result) {
  do {
    DCHECK_NE(ERR_IO_PENDING, result);
    DCHECK_NE(STATE_DONE, io_state());
    DCHECK_NE(STATE_NONE, io_state());
    State state = TakeIOState();
    switch (state) {
      case STATE_SEND_HEADERS:
        DCHECK_EQ(OK, result);
        result = DoSendHeaders();
        DCHECK_NE(STATE_NONE, io_state());
        break;
      case STATE_SEND_HEADERS_COMPLETE:
        result = DoSendHeadersComplete(result);
        DCHECK_NE(STATE_NONE, io_state());
        break;
      case STATE_SEND_BODY:
        DCHECK_EQ(OK, result);
        result = DoSendBody();
        DCHECK_NE(STATE_NONE, io_state());
        break;
      case STATE_SEND_BODY_COMPLETE:
        result = DoSendBodyComplete(result);
        DCHECK_NE(STATE_NONE, io_state());
        break;
      case STATE_SEND_REQUEST_READ_BODY_COMPLETE:
        result = DoSendRequestReadBodyComplete(result);
        DCHECK_NE(STATE_NONE, io_state());
        break;
      case STATE_SEND_REQUEST_COMPLETE:
        result = DoSendRequestComplete(result);
        break;
      case STATE_READ_HEADERS:
        net_log_.BeginEvent(NetLogEventType::HTTP_STREAM_PARSER_READ_HEADERS);
        DCHECK_GE(result, 0);
        result = DoReadHeaders();
        break;
      case STATE_READ_HEADERS_COMPLETE:
        result = DoReadHeadersComplete(result);
        net_log_.EndEventWithNetErrorCode(
            NetLogEventType::HTTP_STREAM_PARSER_READ_HEADERS, result);
        break;
      case STATE_READ_BODY:
        DCHECK_GE(result, 0);
        result = DoReadBody();
        break;
      case STATE_READ_BODY_COMPLETE:
        result = DoReadBodyComplete(result);
        break;
      default:
        NOTREACHED();
    }
  } while (result != ERR_IO_PENDING &&
           (io_state() != STATE_DONE && io_state() != STATE_NONE));

  return result;
}

int HttpStreamParser::DoSendHeaders() {
  int bytes_remaining = request_headers_->BytesRemaining();
  DCHECK_GT(bytes_remaining, 0);

  // Record our best estimate of the 'request time' as the time when we send
  // out the first bytes of the request headers.
  if (bytes_remaining == request_headers_->size()) {
    response_->request_time = base::Time::Now();
  }

  SetIOState(STATE_SEND_HEADERS_COMPLETE);
  return stream_socket_->Write(
      request_headers_.get(), bytes_remaining, io_callback_,
      NetworkTrafficAnnotationTag(traffic_annotation_));
}

int HttpStreamParser::DoSendHeadersComplete(int result) {
  if (result < 0) {
    // In the unlikely case that the headers and body were merged, all the
    // the headers were sent, but not all of the body was, and |result| is
    // an error that this should try reading after, stash the error for now and
    // act like the request was successfully sent.
    const bool retry =
        request_headers_->BytesConsumed() >= request_headers_length_ &&
        ShouldTryReadingOnUploadError(result);
    return rust_state_->machine->upload_write_error(result, retry);
  }

  DCHECK_GE(result, 0);
  sent_bytes_ += base::ByteSize(base::as_unsigned(result));
  request_headers_->DidConsume(result);
  const bool remaining = request_headers_->BytesRemaining() > 0;
  const bool has_upload = !remaining && upload_data_stream_;
  const bool chunked = has_upload && upload_data_stream_->is_chunked();
  const bool nonempty =
      has_upload && !chunked && upload_data_stream_->size() > 0;
  const bool eof = nonempty && upload_data_stream_->IsEOF();
  const auto step = rust_state_->machine->after_header_write(
      remaining, has_upload, chunked, nonempty, eof);
  if (step == http_stream_state::HeaderWriteStep::SendBody) {
    NetLogSendRequestBody(net_log_, upload_data_stream_->size(),
                          upload_data_stream_->is_chunked(),
                          false /* not merged */);
    SetIOState(STATE_SEND_BODY);
  }
  return OK;
}

int HttpStreamParser::DoSendBody() {
  const bool has_buffered = request_body_send_buf_->BytesRemaining() > 0;
  const bool chunked = !has_buffered && upload_data_stream_->is_chunked();
  switch (rust_state_->machine->send_body_step(has_buffered, chunked)) {
    case http_stream_state::BodyStep::Write:
      return stream_socket_->Write(
          request_body_send_buf_.get(),
          request_body_send_buf_->BytesRemaining(), io_callback_,
          NetworkTrafficAnnotationTag(traffic_annotation_));
    case http_stream_state::BodyStep::Finish:
      return OK;
    case http_stream_state::BodyStep::ReadUpload:
      request_body_read_buf_->Clear();
      SetIOState(STATE_SEND_REQUEST_READ_BODY_COMPLETE);
      return upload_data_stream_->Read(
          request_body_read_buf_.get(), request_body_read_buf_->capacity(),
          base::BindOnce(&HttpStreamParser::OnIOComplete,
                         weak_ptr_factory_.GetWeakPtr()));
  }
  NOTREACHED();
}

int HttpStreamParser::DoSendBodyComplete(int result) {
  if (result < 0) {
    // If |result| is an error that this should try reading after, stash the
    // error for now and act like the request was successfully sent.
    return rust_state_->machine->upload_write_error(
        result, ShouldTryReadingOnUploadError(result));
  }

  DCHECK_GE(result, 0);
  sent_bytes_ += base::ByteSize(base::as_unsigned(result));
  request_body_send_buf_->DidConsume(result);

  SetIOState(STATE_SEND_BODY);
  return OK;
}

int HttpStreamParser::DoSendRequestReadBodyComplete(int result) {
  // |result| is the result of read from the request body from the last call to
  // DoSendBody().
  if (result < 0) {
    rust_state_->machine->after_upload_read(result);
    return result;
  }

  // Chunked data needs to be encoded.
  if (upload_data_stream_->is_chunked()) {
    if (result == 0) {  // Reached the end.
      DCHECK(upload_data_stream_->IsEOF());
      rust_state_->machine->mark_last_chunk();
    }
    // Encode the buffer as 1 chunk.
    const std::string_view payload =
        base::as_string_view(request_body_read_buf_->first(result));
    request_body_send_buf_->Clear();
    result = EncodeChunk(payload, request_body_send_buf_->span());
  }

  if (result == 0) {  // Reached the end.
    // Reaching EOF means we can finish sending request body unless the data is
    // chunked. (i.e. No need to send the terminal chunk.)
    DCHECK(upload_data_stream_->IsEOF());
    DCHECK(!upload_data_stream_->is_chunked());
    // Finished sending the request.
    rust_state_->machine->after_upload_read(result);
  } else if (result > 0) {
    request_body_send_buf_->DidAppend(result);
    rust_state_->machine->after_upload_read(result);
    result = 0;
  }
  return result;
}

int HttpStreamParser::DoSendRequestComplete(int result) {
  DCHECK_NE(result, ERR_IO_PENDING);
  request_headers_ = nullptr;
  upload_data_stream_ = nullptr;
  request_body_send_buf_ = nullptr;
  request_body_read_buf_ = nullptr;

  return result;
}

int HttpStreamParser::DoReadHeaders() {
  SetIOState(STATE_READ_HEADERS_COMPLETE);

  // Grow the read buffer if necessary.
  if (read_buf_->RemainingCapacity() == 0) {
    read_buf_->SetCapacity(read_buf_->capacity() + kHeaderBufInitialSize);
  }

  // http://crbug.com/16371: We're seeing |user_buf_->data()| return NULL.
  // See if the user is passing in an IOBuffer with a NULL |data_|.
  CHECK(read_buf_->data());

  return stream_socket_->Read(read_buf_.get(), read_buf_->RemainingCapacity(),
                              io_callback_);
}

int HttpStreamParser::DoReadHeadersComplete(int result) {
  // DoReadHeadersComplete is called with the result of Socket::Read, which is a
  // (byte_count | error), and returns (error | OK).

  result = HandleReadHeaderResult(result);

  // If still reading the headers, just return the result.
  if (io_state() == STATE_READ_HEADERS) {
    return result;
  }

  // If the result is ERR_IO_PENDING, |io_state()| should be STATE_READ_HEADERS.
  DCHECK_NE(ERR_IO_PENDING, result);

  // Preserve the native pointer and lifetime rules: informational responses
  // retain response_, while final/error paths release it before callbacks.
  const bool has_headers = response_->headers != nullptr;
  int status_class = 0;
  if ((rust_state_->machine->upload_error() != OK && result >= 0) ||
      (io_state() != STATE_DONE && has_headers)) {
    status_class = response_->headers->response_code() / 100;
  }
  const auto completion =
      rust_state_->machine->complete_headers(result, has_headers, status_class);
  if (completion.hide_headers) {
    response_->headers = nullptr;
  }
  if (completion.clear_response) {
    response_ = nullptr;
  }
  result = completion.result;
  return result;
}

int HttpStreamParser::DoReadBody() {
  SetIOState(STATE_READ_BODY_COMPLETE);

  // Added to investigate crbug.com/499663.
  CHECK(user_read_buf_.get());

  const auto limit = http_framing::body_read_limit(
      truncate_to_content_length_enabled_, chunked_decoder_ != nullptr,
      rust_state_->machine->body_length(), rust_state_->machine->body_read(),
      user_read_buf_len_);

  // There may be some data left over from reading the response headers.
  if (read_buf_->offset()) {
    const auto read_offset_s = base::checked_cast<size_t>(read_buf_->offset());
    CHECK_GE(read_offset_s, read_buf_unused_offset_);
    const size_t available = read_offset_s - read_buf_unused_offset_;
    if (available) {
      const auto read = http_framing::plan_buffered_read(
          limit, truncate_to_content_length_enabled_, available);
      user_read_buf_->span().copy_prefix_from(
          read_buf_->everything().subspan(read_buf_unused_offset_, read.bytes));
      read_buf_unused_offset_ += read.bytes;
      if (read.clear_buffer) {
        read_buf_->SetCapacity(0);
        read_buf_unused_offset_ = 0;
      }
      if (read.discard_extra) {
        rust_state_->machine->mark_discarded();
      }
      return read.bytes;
    }
    read_buf_->SetCapacity(0);
    read_buf_unused_offset_ = 0;
  }

  // Check to see if we're done reading.
  if (IsResponseBodyComplete()) {
    return 0;
  }

  // DoReadBodyComplete will truncate the amount read if necessary whether the
  // read completes synchronously or asynchronously.
  DCHECK_EQ(0, read_buf_->offset());
  return stream_socket_->Read(user_read_buf_.get(),
                              base::checked_cast<int>(user_read_buf_len_),
                              io_callback_);
}

int HttpStreamParser::DoReadBodyComplete(int result) {
  // Limit the counted bytes before accounting for or decoding the read.
  const int limited_result = http_framing::limit_body_read_result(
      truncate_to_content_length_enabled_, chunked_decoder_ != nullptr,
      rust_state_->machine->body_length(), rust_state_->machine->body_read(),
      user_read_buf_len_, result);
  if (limited_result != result) {
    result = limited_result;
    rust_state_->machine->mark_discarded();
  }

  if (result == 0) {
    switch (http_framing::classify_body_eof(
        IsResponseBodyComplete(), chunked_decoder_ != nullptr,
        rust_state_->machine->body_length())) {
      case http_framing::BodyEof::Complete:
        break;
      case http_framing::BodyEof::IncompleteChunked:
        result = ERR_INCOMPLETE_CHUNKED_ENCODING;
        break;
      case http_framing::BodyEof::LengthMismatch:
        result = ERR_CONTENT_LENGTH_MISMATCH;
        break;
    }
  }

  if (result > 0) {
    received_bytes_ += base::ByteSize(base::as_unsigned(result));
  }

  // Filter incoming data if appropriate.  FilterBuf may return an error.
  if (result > 0 && chunked_decoder_.get()) {
    result = chunked_decoder_->FilterBuf(
        user_read_buf_->first(static_cast<size_t>(result)));
    if (result == 0 && !chunked_decoder_->reached_eof()) {
      // Don't signal completion of the Read call yet or else it'll look like
      // we received end-of-file.  Wait for more data.
      SetIOState(STATE_READ_BODY);
      return OK;
    }
  }

  if (result > 0) {
    rust_state_->machine->add_body_read(result);
  }

  if (result <= 0 || IsResponseBodyComplete()) {
    SetIOState(STATE_DONE);

    // Save the overflow data, which can be in two places.  There may be
    // some left over in |user_read_buf_|, plus there may be more
    // in |read_buf_|.  But the part left over in |user_read_buf_| must have
    // come from the |read_buf_|, so there's room to put it back at the
    // start first.
    const auto read_offset_s = base::checked_cast<size_t>(read_buf_->offset());
    CHECK_GE(read_offset_s, read_buf_unused_offset_);
    const size_t additional_save_amount =
        read_offset_s - read_buf_unused_offset_;
    const bool chunked = chunked_decoder_ != nullptr;
    const auto read_end = http_framing::finish_body_read(
        result, rust_state_->machine->body_length(),
        rust_state_->machine->body_read(), chunked,
        chunked ? chunked_decoder_->bytes_after_eof() : 0);
    result = read_end.result;
    const int save_amount = read_end.save_amount;

    const auto new_capacity =
        base::checked_cast<int>(save_amount + additional_save_amount);
    CHECK_LE(new_capacity, kMaxBufSize);
    if (read_buf_->capacity() < new_capacity) {
      read_buf_->SetCapacity(new_capacity);
    }

    if (save_amount) {
      size_t save_size = base::checked_cast<size_t>(save_amount);
      received_bytes_ -= base::ByteSize(save_size);
      read_buf_->everything().copy_prefix_from(user_read_buf_->span().subspan(
          base::checked_cast<size_t>(result), save_size));
    }
    read_buf_->set_offset(save_amount);
    if (additional_save_amount) {
      read_buf_->span().copy_prefix_from(read_buf_->everything().subspan(
          read_buf_unused_offset_, additional_save_amount));
      read_buf_->set_offset(new_capacity);
    }
    read_buf_unused_offset_ = 0;
  } else {
    // Now waiting for more of the body to be read.
    user_read_buf_ = nullptr;
    user_read_buf_len_ = 0;
  }

  return result;
}

int HttpStreamParser::HandleReadHeaderResult(int result) {
  DCHECK_EQ(0u, read_buf_unused_offset_);

  if (result == 0) {
    result = ERR_CONNECTION_CLOSED;
  }

  if (result == ERR_CONNECTION_CLOSED) {
    const int offset = read_buf_->offset();
    int end_offset = 0;
    switch (http_framing::classify_header_eof(
        offset != 0, connection_is_reused_,
        offset != 0 && url_.SchemeIsCryptographic(),
        response_header_start_offset_ != std::string::npos)) {
      case http_framing::HeaderEof::EmptyResponse:
        SetIOState(STATE_DONE);
        return ERR_EMPTY_RESPONSE;
      case http_framing::HeaderEof::ConnectionClosed:
        SetIOState(STATE_DONE);
        return result;
      case http_framing::HeaderEof::Truncated:
        SetIOState(STATE_DONE);
        return ERR_RESPONSE_HEADERS_TRUNCATED;
      case http_framing::HeaderEof::PartialHeaders:
        SetIOState(STATE_READ_BODY_COMPLETE);
        end_offset = offset;
        break;
      case http_framing::HeaderEof::Http09:
        // All buffered bytes belong to the body.
        break;
    }
    int rv = ParseResponseHeaders(end_offset);
    if (rv < 0) {
      return rv;
    }
    return result;
  }

  if (result < 0) {
    if (result == ERR_SSL_CLIENT_AUTH_CERT_NEEDED) {
      CHECK(url_.SchemeIsCryptographic());
      response_->cert_request_info = base::MakeRefCounted<SSLCertRequestInfo>();
      stream_socket_->GetSSLCertRequestInfo(response_->cert_request_info.get());
    }
    SetIOState(STATE_DONE);
    return result;
  }

  // Record our best estimate of the 'response time' as the time when we read
  // the first bytes of the response headers.
  if (read_buf_->offset() == 0) {
    response_->response_time = response_->original_response_time =
        base::Time::Now();
    // Also keep the time as base::TimeTicks for `first_response_start_time_`
    // and `non_informational_response_start_time_`.
    current_response_start_time_ = base::TimeTicks::Now();
  }

  // For |first_response_start_time_|, use the time that we received the first
  // byte of *any* response- including 1XX, as per the resource timing spec for
  // responseStart (see note at
  // https://www.w3.org/TR/resource-timing-2/#dom-performanceresourcetiming-responsestart).
  if (first_response_start_time_.is_null()) {
    first_response_start_time_ = current_response_start_time_;
  }

  read_buf_->set_offset(read_buf_->offset() + result);
  DCHECK_LE(read_buf_->offset(), read_buf_->capacity());
  DCHECK_GT(result, 0);

  int end_of_header_offset = FindAndParseResponseHeaders(result);

  // Note: -1 is special, it indicates we haven't found the end of headers.
  // Anything less than -1 is a Error, so we bail out.
  if (end_of_header_offset < -1) {
    return end_of_header_offset;
  }

  if (end_of_header_offset == -1) {
    // Prevent growing the headers buffer indefinitely.
    if (rust_state_->machine->header_pending(
            base::checked_cast<size_t>(read_buf_->offset()),
            kMaxHeaderBufSize)) {
      return ERR_RESPONSE_HEADERS_TOO_BIG;
    }
  } else {
    CalculateResponseBodySize();

    // Record the response start time if this response is not informational
    // (non-1xx).
    if (response_->headers->response_code() / 100 != 1) {
      DCHECK(non_informational_response_start_time_.is_null());
      non_informational_response_start_time_ = current_response_start_time_;
    }

    // If the body is zero length, the caller may not call ReadResponseBody,
    // which is where any extra data is copied to read_buf_, so we move the
    // data here.
    const auto end_of_header_offset_s =
        static_cast<size_t>(end_of_header_offset);
    const auto phase =
        rust_state_->machine->header_phase(rust_state_->machine->body_length(),
                                           response_->headers->response_code());
    if (phase != http_stream_state::HeaderPhase::Body) {
      base::span<uint8_t> extra_bytes =
          read_buf_->span_before_offset().subspan(end_of_header_offset_s);
      if (!extra_bytes.empty()) {
        read_buf_->everything().copy_prefix_from(extra_bytes);
      }
      read_buf_->SetCapacity(extra_bytes.size());
      if (phase == http_stream_state::HeaderPhase::Informational) {
        // After processing a 1xx response, the caller will ask for the next
        // header, so reset state to support that. We don't completely ignore a
        // 1xx response because it cannot be returned in reply to a CONNECT
        // request so we return OK here, which lets the caller inspect the
        // response and reject it in the event that we're setting up a CONNECT
        // tunnel.
        response_header_start_offset_ = std::string::npos;
        rust_state_->machine->set_body_length(-1);
        // Record the timing of the 103 Early Hints response for the experiment
        // (https://crbug.com/1093693).
        if (response_->headers->response_code() == HTTP_EARLY_HINTS &&
            first_early_hints_time_.is_null()) {
          first_early_hints_time_ = current_response_start_time_;
        }
        // Now waiting for the second set of headers to be read.
      } else {
        // Only set keep-alive based on final set of headers.
        response_is_keep_alive_ = response_->headers->IsKeepAlive();
        SetIOState(STATE_DONE);
      }
      return OK;
    }

    // Only set keep-alive based on final set of headers.
    response_is_keep_alive_ = response_->headers->IsKeepAlive();

    // Note where the headers stop.
    read_buf_unused_offset_ = end_of_header_offset_s;
    // Now waiting for the body to be read.
  }
  return OK;
}

void HttpStreamParser::RunConfirmHandshakeCallback(int rv) {
  std::move(confirm_handshake_callback_).Run(rv);
}

int HttpStreamParser::FindAndParseResponseHeaders(int new_bytes) {
  DCHECK_GT(new_bytes, 0);
  DCHECK_EQ(0u, read_buf_unused_offset_);
  const auto buffered = read_buf_->span_before_offset();
  const auto boundary = http_framing::find_header_boundary(
      rust::Slice<const uint8_t>(buffered), static_cast<size_t>(new_bytes),
      response_header_start_offset_);
  response_header_start_offset_ = boundary.status_start;
  const size_t end_offset = boundary.header_end;

  if (end_offset == std::string::npos) {
    return -1;
  }

  int rv = ParseResponseHeaders(end_offset);
  if (rv < 0) {
    return rv;
  }
  return end_offset;
}

int HttpStreamParser::ParseResponseHeaders(size_t end_offset) {
  scoped_refptr<HttpResponseHeaders> headers;
  DCHECK_EQ(0u, read_buf_unused_offset_);

  if (response_header_start_offset_ != std::string::npos) {
    received_bytes_ += base::ByteSize(end_offset);
    headers = HttpResponseHeaders::TryToCreate(
        base::as_string_view(read_buf_->everything().first(end_offset)));
    if (!headers) {
      return ERR_INVALID_HTTP_RESPONSE;
    }
    rust_state_->machine->mark_status_line();
  } else {
    // Enough data was read -- there is no status line, so this is HTTP/0.9, or
    // the server is broken / doesn't speak HTTP.

    if (rust_state_->machine->saw_status_line()) {
      // If we saw a status line previously, the server can speak HTTP/1.x so it
      // is not reasonable to interpret the response as an HTTP/0.9 response.
      return ERR_INVALID_HTTP_RESPONSE;
    }

    std::string_view scheme = url_.scheme();
    if (url::DefaultPortForScheme(scheme) != url_.EffectiveIntPort()) {
      // If the port is not the default for the scheme, assume it's not a real
      // HTTP/0.9 response, and fail the request.

      // Allow Shoutcast responses over HTTP, as it's somewhat common and relies
      // on HTTP/0.9 on weird ports to work.
      // See
      // https://groups.google.com/a/chromium.org/forum/#!topic/blink-dev/qS63pYso4P0
      if (read_buf_->offset() < 3 || scheme != "http") {
        return ERR_INVALID_HTTP_RESPONSE;
      }
      const auto prefix = read_buf_->everything().first(3u);
      if (!http_framing::starts_with_icy(rust::Slice<const uint8_t>(prefix))) {
        return ERR_INVALID_HTTP_RESPONSE;
      }
    }

    headers = base::MakeRefCounted<HttpResponseHeaders>(
        std::string("HTTP/0.9 200 OK"));
  }

  // Check for multiple Content-Length headers when the response is not
  // chunked-encoded.  If they exist, and have distinct values, it's a potential
  // response smuggling attack.
  if (!headers->IsChunkEncoded()) {
    if (HttpUtil::HeadersContainMultipleCopiesOfField(*headers,
                                                      "Content-Length")) {
      return ERR_RESPONSE_HEADERS_MULTIPLE_CONTENT_LENGTH;
    }
  }

  // Check for multiple Content-Disposition or Location headers.  If they exist,
  // it's also a potential response smuggling attack.
  if (HttpUtil::HeadersContainMultipleCopiesOfField(*headers,
                                                    "Content-Disposition")) {
    return ERR_RESPONSE_HEADERS_MULTIPLE_CONTENT_DISPOSITION;
  }
  if (HttpUtil::HeadersContainMultipleCopiesOfField(*headers, "Location")) {
    return ERR_RESPONSE_HEADERS_MULTIPLE_LOCATION;
  }

  response_->headers = headers;
  if (headers->GetHttpVersion() == HttpVersion(0, 9)) {
    response_->connection_info = HttpConnectionInfo::kHTTP0_9;
  } else if (headers->GetHttpVersion() == HttpVersion(1, 0)) {
    response_->connection_info = HttpConnectionInfo::kHTTP1_0;
  } else if (headers->GetHttpVersion() == HttpVersion(1, 1)) {
    response_->connection_info = HttpConnectionInfo::kHTTP1_1;
  }
  DVLOG(1) << __func__ << "() content_length = \""
           << response_->headers->GetContentLength()
                  .transform(&base::ByteSizeDelta::FromByteSize)
                  .value_or(base::ByteSizeDelta(-1))
           << "\n\""
           << " headers = \"" << GetResponseHeaderLines(*response_->headers)
           << "\"";
  return OK;
}

void HttpStreamParser::CalculateResponseBodySize() {
  // The CONNECT caller handles a successful tunnel response.
  const auto method_bytes = base::as_byte_span(method_);
  switch (
      http_framing::body_length_source(response_->headers->response_code(),
                                       rust::Slice<const uint8_t>(method_bytes),
                                       rust_state_->machine->body_length())) {
    case http_framing::BodyLengthSource::NoBody:
      rust_state_->machine->set_body_length(0);
      return;
    case http_framing::BodyLengthSource::RetainLength:
      return;
    case http_framing::BodyLengthSource::ReadHeaders:
      break;
  }

  if (response_->headers->IsChunkEncoded()) {
    chunked_decoder_ = std::make_unique<HttpChunkedDecoder>();
    return;
  }
  if (const auto length = response_->headers->GetContentLength()) {
    rust_state_->machine->set_body_length(length->InBytes());
  }
}

bool HttpStreamParser::IsResponseBodyComplete() const {
  const bool chunked = chunked_decoder_ != nullptr;
  return http_framing::is_body_complete(
      chunked, chunked && chunked_decoder_->reached_eof(),
      rust_state_->machine->body_length(), rust_state_->machine->body_read());
}

bool HttpStreamParser::CanFindEndOfResponse() const {
  return http_framing::can_find_end(chunked_decoder_ != nullptr,
                                    rust_state_->machine->body_length());
}

bool HttpStreamParser::IsMoreDataBuffered() const {
  return read_buf_->offset() > 0 &&
         static_cast<size_t>(read_buf_->offset()) > read_buf_unused_offset_;
}

bool HttpStreamParser::CanReuseConnection() const {
  if (!http_framing::can_consider_reuse(chunked_decoder_ != nullptr,
                                        rust_state_->machine->body_length(),
                                        response_is_keep_alive_)) {
    return false;
  }

  // Only inspect buffered data once the body is complete. Query the socket
  // after framing and the buffered data have made reuse possible.
  return http_framing::can_reuse_after_body(
             IsResponseBodyComplete() && IsMoreDataBuffered(),
             rust_state_->machine->discarded()) &&
         stream_socket_->IsConnected();
}

void HttpStreamParser::OnConnectionClose() {
  // This is to ensure `stream_socket_` doesn't get dangling on connection
  // close.
  stream_socket_ = nullptr;
}

int HttpStreamParser::EncodeChunk(std::string_view payload,
                                  base::span<uint8_t> output) {
  const auto chunk = http_framing::format_chunk(payload.size(), output.size());
  if (chunk.encoded_size == 0) {
    return ERR_INVALID_ARGUMENT;
  }

  // Preserve the order and overlapping-copy semantics of SpanWriter. Only the
  // initialized framing bytes cross the bridge.
  auto writer = base::SpanWriter(output);
  const auto header = base::span<const uint8_t>(chunk.header);
  writer.Write(header.subspan(chunk.header_start));
  if (!payload.empty()) {
    writer.Write(base::as_byte_span(payload));
  }
  writer.Write(base::span<const uint8_t>(chunk.trailer));
  return static_cast<int>(chunk.encoded_size);
}

// static
bool HttpStreamParser::ShouldMergeRequestHeadersAndBody(
    const std::string& request_headers,
    const UploadDataStream* request_body) {
  if (!request_body || !request_body->IsInMemory()) {
    return false;
  }
  return http_stream_state::should_merge(true, true, request_body->size(),
                                         request_headers.size(),
                                         kMaxMergedHeaderAndBodySize);
}

bool HttpStreamParser::SendRequestBuffersEmpty() {
  return request_headers_ == nullptr && request_body_send_buf_ == nullptr &&
         request_body_read_buf_ == nullptr;
}

}  // namespace net
