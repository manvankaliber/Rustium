// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/delayed_stream_socket.h"

#include <limits>
#include <memory>
#include <string>
#include <utility>

#include "base/auto_reset.h"
#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "base/memory/weak_ptr.h"
#include "base/task/sequenced_task_runner.h"
#include "base/time/time.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/socket/bandwidth_throttle.h"
#include "net/socket/delayed_stream_socket.rs.h"
#include "net/socket/stream_socket.h"

namespace net {

namespace {

using delayed_stream_socket::ReadAction;
using delayed_stream_socket::WriteAction;
using delayed_stream_socket::WritePlan;

int64_t NowMicros() {
  return base::TimeTicks::Now().since_origin().InMicroseconds();
}

// Size of the scratch buffer for reading from / writing to the inner socket.
// 32KB is large enough for efficiency, small enough to avoid large transient
// allocations per IO.
constexpr int kInnerReadBufferSize = 32 * 1024;
constexpr int kInnerWriteBufferSize = 32 * 1024;

}  // namespace

DelayedStreamSocket::DelayedStreamSocket(
    std::unique_ptr<StreamSocket> stream_socket,
    const DelayedSocketConfig& config,
    scoped_refptr<BandwidthThrottle> download_throttle,
    scoped_refptr<BandwidthThrottle> upload_throttle)
    : wrapped_socket_(std::move(stream_socket)),
      config_(config),
      download_throttle_(std::move(download_throttle)),
      upload_throttle_(std::move(upload_throttle)),
      pipeline_(delayed_stream_socket::new_pipeline(
          config.rtt.InMicroseconds(),
          config.download_throughput_bytes_per_sec.value_or(0),
          config.upload_throughput_bytes_per_sec.value_or(0),
          !!download_throttle_,
          !!upload_throttle_)),
      inner_read_buffer_(
          base::MakeRefCounted<IOBufferWithSize>(kInnerReadBufferSize)),
      inner_write_buffer_(
          base::MakeRefCounted<IOBufferWithSize>(kInnerWriteBufferSize)) {
  // Finite throughput requires a shared throttle; a null throttle implies
  // unconstrained throughput (std::nullopt).
  CHECK(download_throttle_ ||
        !config_.download_throughput_bytes_per_sec.has_value());
  CHECK(upload_throttle_ ||
        !config_.upload_throughput_bytes_per_sec.has_value());
}

void DelayedStreamSocket::ScheduleBufferTimer(bool upload, bool fired) {
  auto& timer = upload ? upload_timer_ : download_timer_;
  if (timer.IsRunning()) {
    return;
  }
  auto plan = pipeline_->timer_plan(upload, NowMicros(), fired);
  auto weak = upload ? upload_buffer_weak_factory_.GetWeakPtr()
                     : weak_factory_.GetWeakPtr();
  if (plan.notify) {
    auto callback = upload ? &DelayedStreamSocket::OnUploadDataReady
                           : &DelayedStreamSocket::TryFulfillRead;
    base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE, base::BindOnce(callback, std::move(weak)));
  } else if (plan.delay_us >= 0) {
    timer.Start(FROM_HERE, base::Microseconds(plan.delay_us),
                base::BindOnce(&DelayedStreamSocket::OnBufferTimer,
                               std::move(weak), upload));
  }
}

void DelayedStreamSocket::OnBufferTimer(bool upload) {
  ScheduleBufferTimer(upload, /*fired=*/true);
}

void DelayedStreamSocket::DidPull(bool upload,
                                  int bytes,
                                  bool space_available) {
  if (space_available) {
    auto callback =
        upload ? base::BindOnce(&DelayedStreamSocket::OnUploadSpaceAvailable,
                                upload_buffer_weak_factory_.GetWeakPtr())
               : base::BindOnce(&DelayedStreamSocket::OnDownloadSpaceAvailable,
                                weak_factory_.GetWeakPtr());
    base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE, std::move(callback));
  }
  if (bytes > 0) {
    ScheduleBufferTimer(upload);
  }
}

DelayedStreamSocket::~DelayedStreamSocket() = default;

// --- Connect ---

int DelayedStreamSocket::Connect(CompletionOnceCallback callback) {
  // No re-entrant Connect while a prior Connect is still in flight: the
  // previous attempt's callback is on the way to the consumer and would
  // be lost. In the passthrough branch below (no configured latency)
  // the wrapped socket diagnoses its own re-entry.
  CHECK(!connect_pending_);

  // Reset the per-session usage bit on reconnect so `WasEverUsed()`
  // reflects activity on the current session, matching TCPClientSocket.
  if (previously_disconnected_) {
    was_ever_used_ = false;
    previously_disconnected_ = false;
  }

  // Sync passthrough when no latency is configured. Skip
  // `connect_pending_` here: the wrapped socket owns the pending state
  // and IsConnected() delegates to it, so a shape-free wrapper matches
  // the wrapped socket's own semantics exactly.
  if (!config_.rtt.is_positive()) {
    return wrapped_socket_->Connect(std::move(callback));
  }

  // Shaping path: from here until the consumer's callback fires we are
  // pending, so IsConnected()/IsConnectedAndIdle() must report false
  // even between wrapped-Connect completion and our latency timer
  // firing (during that window wrapped_socket_->IsConnected() may
  // already be true but the consumer has not been signalled).
  connect_pending_ = true;
  // Timestamp Connect() entry so ScheduleConnectCompletion can model a full
  // RTT measured from here rather than adding a full RTT on top of however
  // long the inner connect took.
  const base::TimeTicks connect_started = base::TimeTicks::Now();
  auto [for_async, for_sync] = base::SplitOnceCallback(std::move(callback));
  int rv = wrapped_socket_->Connect(base::BindOnce(
      &DelayedStreamSocket::ScheduleConnectCompletion,
      weak_factory_.GetWeakPtr(), std::move(for_async), connect_started));
  if (rv == ERR_IO_PENDING) {
    return ERR_IO_PENDING;
  }
  ScheduleConnectCompletion(std::move(for_sync), connect_started, rv);
  return ERR_IO_PENDING;
}

void DelayedStreamSocket::ScheduleConnectCompletion(
    CompletionOnceCallback callback,
    base::TimeTicks connect_started,
    int result) {
  CHECK(config_.rtt.is_positive());
  const base::TimeDelta delay = base::Microseconds(pipeline_->connect_delay(
      (base::TimeTicks::Now() - connect_started).InMicroseconds()));
  connect_timer_.Start(
      FROM_HERE, delay,
      base::BindOnce(&DelayedStreamSocket::OnConnectTimerFired,
                     weak_factory_.GetWeakPtr(), std::move(callback), result));
}

void DelayedStreamSocket::OnConnectTimerFired(CompletionOnceCallback callback,
                                              int result) {
  connect_pending_ = false;
  std::move(callback).Run(result);
}

// --- Read ---

int DelayedStreamSocket::Read(IOBuffer* buffer,
                              int buffer_len,
                              CompletionOnceCallback callback) {
  CHECK(buffer);
  CHECK_GT(buffer_len, 0);
  CHECK(!pending_read_callback_);
  CHECK(!pending_read_if_ready_callback_);

  if (IsReadPassthrough()) {
    int rv = wrapped_socket_->Read(
        buffer, buffer_len,
        base::BindOnce(&DelayedStreamSocket::DidCompletePassthroughIO,
                       weak_factory_.GetWeakPtr(), std::move(callback)));
    if (rv > 0) {
      was_ever_used_ = true;
    }
    return rv;
  }

  return ReadShaped(buffer, buffer_len, std::move(callback),
                    /*readiness_only=*/false);
}

int DelayedStreamSocket::ReadIfReady(IOBuffer* buffer,
                                     int buffer_len,
                                     CompletionOnceCallback callback) {
  CHECK(buffer);
  CHECK_GT(buffer_len, 0);
  CHECK(!pending_read_callback_);
  CHECK(!pending_read_if_ready_callback_);

  if (IsReadPassthrough()) {
    int rv = wrapped_socket_->ReadIfReady(
        buffer, buffer_len,
        base::BindOnce(&DelayedStreamSocket::DidCompletePassthroughIO,
                       weak_factory_.GetWeakPtr(), std::move(callback)));
    if (rv > 0) {
      was_ever_used_ = true;
    }
    return rv;
  }

  return ReadShaped(buffer, buffer_len, std::move(callback),
                    /*readiness_only=*/true);
}

int DelayedStreamSocket::ReadShaped(IOBuffer* buffer,
                                    int buffer_len,
                                    CompletionOnceCallback callback,
                                    bool readiness_only) {
  auto plan = pipeline_->plan_read(NowMicros(), buffer_len, readiness_only,
                                   /*pending=*/false);
  if (plan.action == ReadAction::Copy) {
    const int bytes = ReadIntoCaller(buffer, buffer_len);
    if (bytes > 0) {
      MaybeStartInnerRead();
      was_ever_used_ = true;
      return bytes;
    }
  }
  if (plan.action == ReadAction::Complete) {
    return plan.value;
  }
  if (!wrapped_socket_->IsConnected() && pipeline_->download_empty()) {
    return ERR_SOCKET_NOT_CONNECTED;
  }
  if (readiness_only) {
    pending_read_if_ready_callback_ = std::move(callback);
  } else {
    pending_read_buffer_ = buffer;
    pending_read_buffer_len_ = buffer_len;
    pending_read_callback_ = std::move(callback);
  }
  TryFulfillRead();
  MaybeStartInnerRead();
  return ERR_IO_PENDING;
}

int DelayedStreamSocket::CancelReadIfReady() {
  // In passthrough mode the caller's ReadIfReady went straight to the inner
  // socket; we must forward the cancellation or the inner read stays
  // pending and eventually fires unexpectedly.
  if (IsReadPassthrough()) {
    return wrapped_socket_->CancelReadIfReady();
  }
  pending_read_if_ready_callback_.Reset();
  // Cancel any already-posted trampoline so the consumer's callback does
  // not fire after this returns (Socket::CancelReadIfReady contract).
  pending_read_if_ready_dispatch_.Cancel();
  pipeline_->cancel_download();
  download_throttle_cancellation_ = BandwidthThrottle::CancellationHandle();
  // We deliberately do not cancel inner reads on the pipeline path: data in
  // the buffer is kept for future reads.
  return OK;
}

bool DelayedStreamSocket::IsReadPassthrough() const {
  // `download_throttle_` is null when download bandwidth is unlimited.
  return !config_.rtt.is_positive() && !download_throttle_;
}

void DelayedStreamSocket::MaybeStartInnerRead() {
  if (!processing_inner_read_) {
    StartInnerRead();
  }
}

int DelayedStreamSocket::ReadIntoCaller(IOBuffer* buffer, int buffer_len) {
  auto dest = buffer->span().first(static_cast<size_t>(buffer_len));
  auto transfer =
      pipeline_->pull_download(NowMicros(), {dest.data(), dest.size()});
  DidPull(/*upload=*/false, transfer.bytes, transfer.space_available);
  return transfer.bytes;
}

void DelayedStreamSocket::CompleteRead(int result) {
  // Move state out cleanly so the callback can never observe stale member
  // state. Route the actual invocation through DispatchPendingCompletion
  // so:
  //   * the consumer's callback never fires on a stack that is still
  //     inside Read() / StartInnerRead() / OnInnerReadComplete(); the
  //     consumer is allowed to destroy the socket inside the callback;
  //   * Disconnect()/dtor cancels the pending completion per the Socket
  //     contract (the trampoline is WeakPtr-bound);
  //   * the caller's IOBuffer is held alive across the post hop (carried
  //     as the `keep_alive` parameter).
  scoped_refptr<IOBuffer> held_buffer = std::move(pending_read_buffer_);
  pending_read_buffer_len_ = 0;
  CompletionOnceCallback callback = std::move(pending_read_callback_);
  base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE,
      base::BindOnce(&DelayedStreamSocket::DispatchPendingCompletion,
                     weak_factory_.GetWeakPtr(), std::move(held_buffer),
                     std::move(callback), result));
}

void DelayedStreamSocket::CompleteReadIfReady(int result) {
  // See CompleteRead for the rationale. ReadIfReady never holds the
  // caller's IOBuffer, so the trampoline carries a null buffer ref.
  //
  // The trampoline post is wrapped in a CancelableOnceClosure so that
  // CancelReadIfReady() can cancel it even after the callback has been
  // moved out of `pending_read_if_ready_callback_`. Without this the
  // consumer's callback could still run after CancelReadIfReady() returns.
  CompletionOnceCallback callback = std::move(pending_read_if_ready_callback_);
  pending_read_if_ready_dispatch_.Reset(base::BindOnce(
      &DelayedStreamSocket::DispatchPendingCompletion,
      weak_factory_.GetWeakPtr(),
      /*keep_alive=*/scoped_refptr<IOBuffer>(), std::move(callback), result));
  base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE, pending_read_if_ready_dispatch_.callback());
}

void DelayedStreamSocket::DispatchPendingCompletion(
    scoped_refptr<IOBuffer> /*keep_alive*/,
    CompletionOnceCallback callback,
    int result) {
  // `keep_alive` is intentionally unused; the parameter exists solely to
  // hold a reference to the consumer's IOBuffer across the posted-task hop
  // (per the Socket contract).
  //
  // Chokepoint for all async Read/Write completions: set the
  // WasEverUsed() bit only on a positive byte count, matching
  // TCPClientSocket. Read errors, EOF (0), and ReadIfReady's readiness
  // signal (OK == 0) do NOT flip the bit.
  if (result > 0) {
    was_ever_used_ = true;
  }
  std::move(callback).Run(result);
}

void DelayedStreamSocket::DidCompletePassthroughIO(
    CompletionOnceCallback callback,
    int result) {
  if (result > 0) {
    was_ever_used_ = true;
  }
  std::move(callback).Run(result);
}

void DelayedStreamSocket::StartInnerRead(bool allow_while_throttled) {
  base::AutoReset<bool> pumping(&processing_inner_read_, true);
  while (const int read_size = pipeline_->start_inner_read(
             kInnerReadBufferSize, allow_while_throttled)) {
    // A space notification may start one read while a grant is pending.
    allow_while_throttled = false;
    int rv = wrapped_socket_->Read(
        inner_read_buffer_.get(), read_size,
        base::BindOnce(&DelayedStreamSocket::OnInnerReadComplete,
                       weak_factory_.GetWeakPtr()));
    if (rv == ERR_IO_PENDING) {
      return;
    }
    ProcessInnerReadResult(rv);
  }
}

void DelayedStreamSocket::OnInnerReadComplete(int result) {
  ProcessInnerReadResult(result);
  MaybeStartInnerRead();
}

void DelayedStreamSocket::ProcessInnerReadResult(int result) {
  base::span<const uint8_t> data;
  if (result > 0) {
    data = inner_read_buffer_->span().first(static_cast<size_t>(result));
  }
  const bool wake = pipeline_->finish_inner_read(
      result > 0 ? NowMicros() : 0, result, base::SpanToRustSlice(data));
  if (result > 0) {
    ScheduleBufferTimer(/*upload=*/false);
  }
  if (wake) {
    TryFulfillRead();
  }
}

void DelayedStreamSocket::OnDownloadSpaceAvailable() {
  StartInnerRead(/*allow_while_throttled=*/true);
}

void DelayedStreamSocket::TryFulfillRead() {
  if (!pending_read_if_ready_callback_ && !pending_read_callback_) {
    return;
  }
  const bool readiness_only = !!pending_read_if_ready_callback_;
  auto plan =
      pipeline_->plan_read(NowMicros(),
                           readiness_only ? std::numeric_limits<int>::max()
                                          : pending_read_buffer_len_,
                           readiness_only, /*pending=*/true);
  switch (plan.action) {
    case ReadAction::Wait:
      return;
    case ReadAction::Throttle:
      download_throttle_cancellation_ = download_throttle_->RequestBytes(
          plan.value,
          base::BindOnce(&DelayedStreamSocket::OnDownloadThrottleReady,
                         weak_factory_.GetWeakPtr(), plan.value));
      return;
    case ReadAction::Copy: {
      int bytes =
          ReadIntoCaller(pending_read_buffer_.get(), pending_read_buffer_len_);
      if (bytes > 0) {
        CompleteRead(bytes);
        MaybeStartInnerRead();
      }
      return;
    }
    case ReadAction::Complete:
      if (readiness_only) {
        CompleteReadIfReady(plan.value);
      } else {
        CompleteRead(plan.value);
      }
      return;
  }
}

void DelayedStreamSocket::OnDownloadThrottleReady(int granted_bytes) {
  pipeline_->grant_download(granted_bytes);
  TryFulfillRead();
  MaybeStartInnerRead();
}

// --- Write ---

int DelayedStreamSocket::Write(
    IOBuffer* buffer,
    int buffer_len,
    CompletionOnceCallback callback,
    const NetworkTrafficAnnotationTag& traffic_annotation) {
  CHECK(buffer);
  CHECK_GT(buffer_len, 0);
  CHECK(!pending_write_callback_);

  if (!config_.rtt.is_positive() && !upload_throttle_) {
    int rv = wrapped_socket_->Write(
        buffer, buffer_len,
        base::BindOnce(&DelayedStreamSocket::DidCompletePassthroughIO,
                       weak_factory_.GetWeakPtr(), std::move(callback)),
        traffic_annotation);
    if (rv > 0) {
      was_ever_used_ = true;
    }
    return rv;
  }

  // Reject Write on a disconnected inner socket synchronously (matches
  // Socket::Write's ERR_SOCKET_NOT_CONNECTED contract). The wrapper has
  // no read-buffer analog to preserve, so this is unconditional in the
  // shaping path.
  if (!wrapped_socket_->IsConnected()) {
    return ERR_SOCKET_NOT_CONNECTED;
  }

  int accepted =
      PushUpload(buffer, buffer_len, traffic_annotation.unique_id_hash_code);
  if (accepted == 0) {
    pending_write_callback_ = std::move(callback);
    pending_write_buffer_ = buffer;
    pending_write_buffer_len_ = buffer_len;
    stashed_write_annotation_ =
        MutableNetworkTrafficAnnotationTag(traffic_annotation);
    return ERR_IO_PENDING;
  }
  if (accepted < buffer_len) {
    MaybeDrainUploadBuffer();
    was_ever_used_ = true;
    return accepted;
  }

  // The bytes are owned by the pipeline. Retain the callback until they drain.
  pending_write_callback_ = std::move(callback);
  pending_write_buffer_len_ = accepted;
  MaybeDrainUploadBuffer();
  return ERR_IO_PENDING;
}

int DelayedStreamSocket::PushUpload(IOBuffer* buffer,
                                    int buffer_len,
                                    int32_t annotation) {
  auto data = buffer->span().first(static_cast<size_t>(buffer_len));
  int accepted = pipeline_->push_upload(
      NowMicros(), base::SpanToRustSlice(data), annotation);
  if (accepted > 0) {
    ScheduleBufferTimer(/*upload=*/true);
  }
  return accepted;
}

WritePlan DelayedStreamSocket::PrepareUpload(int granted_bytes) {
  auto dest = inner_write_buffer_->span();
  return pipeline_->prepare_upload(NowMicros(), {dest.data(), dest.size()},
                                   granted_bytes);
}

void DelayedStreamSocket::MaybeDrainUploadBuffer(int granted_bytes) {
  RunUpload(PrepareUpload(granted_bytes));
}

void DelayedStreamSocket::OnUploadThrottleReady(int granted_bytes) {
  MaybeDrainUploadBuffer(granted_bytes);
}

void DelayedStreamSocket::RunUpload(WritePlan plan) {
  for (;;) {
    switch (plan.action) {
      case WriteAction::Wait:
        return;
      case WriteAction::Throttle:
        upload_throttle_cancellation_ = upload_throttle_->RequestBytes(
            plan.value,
            base::BindOnce(&DelayedStreamSocket::OnUploadThrottleReady,
                           weak_factory_.GetWeakPtr(), plan.value));
        return;
      case WriteAction::Fail:
        upload_timer_.Stop();
        upload_buffer_weak_factory_.InvalidateWeakPtrs();
        if (pending_write_callback_) {
          CompleteWrite(plan.value);
        }
        return;
      case WriteAction::Complete:
        CompleteWrite(plan.value);
        return;
      case WriteAction::Drain:
        plan = PrepareUpload(/*granted_bytes=*/0);
        continue;
      case WriteAction::Submit:
        break;
    }

    // Rust has committed the chunk before we call into the wrapped socket.
    // Reusing the scratch buffer for partial writes avoids copying on retries.
    if (plan.offset == 0) {
      DidPull(/*upload=*/true, plan.chunk_size, plan.space_available);
    }
    auto chunk = base::MakeRefCounted<DrainableIOBuffer>(
        inner_write_buffer_, static_cast<size_t>(plan.chunk_size));
    if (plan.offset > 0) {
      chunk->DidConsume(plan.offset);
    }
    int rv = wrapped_socket_->Write(
        chunk.get(), plan.value,
        base::BindOnce(&DelayedStreamSocket::OnInnerWriteComplete,
                       weak_factory_.GetWeakPtr()),
        NetworkTrafficAnnotationTag(
            CreateMutableNetworkTrafficAnnotationTag(plan.annotation)));
    if (rv == ERR_IO_PENDING) {
      return;
    }
    plan = pipeline_->finish_inner_write(
        rv,
        pending_write_callback_ && !pending_write_buffer_
            ? pending_write_buffer_len_
            : 0,
        ERR_CONNECTION_CLOSED);
  }
}

void DelayedStreamSocket::OnInnerWriteComplete(int result) {
  RunUpload(pipeline_->finish_inner_write(
      result,
      pending_write_callback_ && !pending_write_buffer_
          ? pending_write_buffer_len_
          : 0,
      ERR_CONNECTION_CLOSED));
}

void DelayedStreamSocket::CompleteWrite(int result) {
  pending_write_buffer_ = nullptr;
  pending_write_buffer_len_ = 0;
  base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE,
      base::BindOnce(&DelayedStreamSocket::DispatchPendingCompletion,
                     weak_factory_.GetWeakPtr(), scoped_refptr<IOBuffer>(),
                     std::move(pending_write_callback_), result));
}

void DelayedStreamSocket::OnUploadDataReady() {
  MaybeDrainUploadBuffer();
}

void DelayedStreamSocket::OnUploadSpaceAvailable() {
  if (!pending_write_callback_ || !pending_write_buffer_) {
    return;
  }
  int accepted =
      PushUpload(pending_write_buffer_.get(), pending_write_buffer_len_,
                 stashed_write_annotation_.unique_id_hash_code);
  if (accepted == 0) {
    return;
  }

  // Keep the stashed buffer in place during the drain so a synchronous
  // failure can complete this write, while a successful drain leaves its
  // completion to this method.
  MaybeDrainUploadBuffer();
  if (pending_write_callback_) {
    CompleteWrite(accepted);
  }
}

// --- Passthrough methods ---

int DelayedStreamSocket::SetReceiveBufferSize(int32_t size) {
  return wrapped_socket_->SetReceiveBufferSize(size);
}

int DelayedStreamSocket::SetSendBufferSize(int32_t size) {
  return wrapped_socket_->SetSendBufferSize(size);
}

void DelayedStreamSocket::SetDnsAliases(base::flat_set<std::string> aliases) {
  wrapped_socket_->SetDnsAliases(std::move(aliases));
}

const base::flat_set<std::string>& DelayedStreamSocket::GetDnsAliases() const {
  return wrapped_socket_->GetDnsAliases();
}

void DelayedStreamSocket::Disconnect() {
  connect_timer_.Stop();
  connect_pending_ = false;

  download_timer_.Stop();
  upload_timer_.Stop();
  pipeline_->reset();
  processing_inner_read_ = false;
  pending_read_callback_.Reset();
  pending_read_buffer_ = nullptr;
  pending_read_buffer_len_ = 0;
  pending_read_if_ready_callback_.Reset();
  pending_read_if_ready_dispatch_.Cancel();
  download_throttle_cancellation_ = BandwidthThrottle::CancellationHandle();
  stashed_write_annotation_ = MutableNetworkTrafficAnnotationTag();
  pending_write_callback_.Reset();
  pending_write_buffer_ = nullptr;
  pending_write_buffer_len_ = 0;
  upload_throttle_cancellation_ = BandwidthThrottle::CancellationHandle();
  upload_buffer_weak_factory_.InvalidateWeakPtrs();

  // Consumed by the next `Connect()` to reset `was_ever_used_`, matching
  // TCPClientSocket's `previously_disconnected_` pattern.
  previously_disconnected_ = true;

  weak_factory_.InvalidateWeakPtrs();
  wrapped_socket_->Disconnect();
}

bool DelayedStreamSocket::IsConnected() const {
  // While our own Connect is in flight, the wrapped socket may already
  // have completed its Connect but our caller hasn't been signalled OK
  // yet. Report not-yet-connected so callers respect the wrapper's
  // state machine. `connect_pending_` covers the window from Connect()
  // entry until our latency callback fires, which is strictly wider
  // than `connect_timer_.IsRunning()` (the timer is not yet armed
  // between Connect() and the wrapped socket's async completion).
  if (connect_pending_) {
    return false;
  }
  // Per StreamSocket::IsConnected: "True is returned if the connection
  // was terminated, but there is unread data in the incoming buffer."
  // The read-ahead sitting in the download queue counts as unread data,
  // so keep reporting connected until it drains, even after the wrapped
  // socket has closed.
  return wrapped_socket_->IsConnected() || !pipeline_->download_empty();
}

bool DelayedStreamSocket::IsConnectedAndIdle() const {
  // See IsConnected(): don't lie about idle-ness while our own Connect
  // delay hasn't fired the consumer's callback yet.
  if (connect_pending_) {
    return false;
  }
  // Buffered read-ahead bytes that the consumer hasn't pulled yet count as
  // pending data on this StreamSocket; if we reported "idle" with those
  // bytes still sitting in our buffer a socket-pool reuse would deliver
  // stale data to the next transaction.
  return wrapped_socket_->IsConnectedAndIdle() && pipeline_->download_empty();
}

int DelayedStreamSocket::GetPeerAddress(IPEndPoint* address) const {
  return wrapped_socket_->GetPeerAddress(address);
}

int DelayedStreamSocket::GetLocalAddress(IPEndPoint* address) const {
  return wrapped_socket_->GetLocalAddress(address);
}

const NetLogWithSource& DelayedStreamSocket::NetLog() const {
  return wrapped_socket_->NetLog();
}

bool DelayedStreamSocket::WasEverUsed() const {
  // Per `StreamSocket::WasEverUsed`, layered sockets must report whether
  // their *own* Read()/Write() methods were called, not the inner
  // transport's. The wrapper's Connect already exchanges latency-modelled
  // bytes with the inner socket (e.g. read-ahead), so delegating would
  // report "used" before the consumer had a chance to call us.
  return was_ever_used_;
}

NextProto DelayedStreamSocket::GetNegotiatedProtocol() const {
  return wrapped_socket_->GetNegotiatedProtocol();
}

bool DelayedStreamSocket::GetSSLInfo(SSLInfo* ssl_info) {
  return wrapped_socket_->GetSSLInfo(ssl_info);
}

int64_t DelayedStreamSocket::GetTotalReceivedBytes() const {
  return wrapped_socket_->GetTotalReceivedBytes();
}

void DelayedStreamSocket::ApplySocketTag(const SocketTag& tag) {
  wrapped_socket_->ApplySocketTag(tag);
}

void DelayedStreamSocket::SetBeforeConnectCallback(
    const BeforeConnectCallback& before_connect_callback) {
  wrapped_socket_->SetBeforeConnectCallback(before_connect_callback);
}

int DelayedStreamSocket::ConfirmHandshake(CompletionOnceCallback callback) {
  return wrapped_socket_->ConfirmHandshake(std::move(callback));
}

std::optional<std::string_view>
DelayedStreamSocket::GetPeerApplicationSettings() const {
  return wrapped_socket_->GetPeerApplicationSettings();
}

void DelayedStreamSocket::GetSSLCertRequestInfo(
    SSLCertRequestInfo* cert_request_info) const {
  wrapped_socket_->GetSSLCertRequestInfo(cert_request_info);
}

}  // namespace net
