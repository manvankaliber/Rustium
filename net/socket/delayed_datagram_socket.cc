// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/delayed_datagram_socket.h"

#include <memory>
#include <utility>

#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/notreached.h"
#include "base/task/sequenced_task_runner.h"
#include "base/thread_annotations.h"
#include "base/time/time.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/socket/delayed_datagram.rs.h"

namespace net {

namespace {

// Scratch buffer for inner UDP reads. Sized to comfortably hold a maximum
// UDP datagram.
constexpr int kInnerReadBufferSize = 64 * 1024;

int64_t NowMicros() {
  return base::TimeTicks::Now().since_origin().InMicroseconds();
}

// Transfer Rust-owned bytes to the native socket without copying the datagram.
class SendBuffer : public IOBuffer {
 public:
  explicit SendBuffer(rust::Vec<uint8_t> bytes) : bytes_(std::move(bytes)) {
    SetSpan(base::span<uint8_t>(bytes_));
  }

 private:
  ~SendBuffer() override { ClearSpan(); }

  rust::Vec<uint8_t> bytes_;
};

}  // namespace

DelayedDatagramSocket::DelayedDatagramSocket(
    std::unique_ptr<DatagramClientSocket> socket,
    const DelayedSocketConfig& config,
    scoped_refptr<BandwidthThrottle> download_throttle,
    scoped_refptr<BandwidthThrottle> upload_throttle)
    : wrapped_socket_(std::move(socket)),
      download_throttle_(std::move(download_throttle)),
      upload_throttle_(std::move(upload_throttle)),
      inner_read_buffer_(
          base::MakeRefCounted<IOBufferWithSize>(kInnerReadBufferSize)),
      state_(delayed_datagram::new_state(
          (config.rtt / 2).InMicroseconds(),
          config.rtt.is_positive() || upload_throttle_,
          !!upload_throttle_,
          !!download_throttle_)) {
  // Finite throughput requires a shared throttle; a null throttle implies
  // unconstrained throughput (std::nullopt). Matches DelayedStreamSocket's
  // invariant so the factory's per-profile throttle wiring is uniform
  // across TCP and UDP.
  CHECK(download_throttle_ ||
        !config.download_throughput_bytes_per_sec.has_value());
  CHECK(upload_throttle_ ||
        !config.upload_throughput_bytes_per_sec.has_value());
}

DelayedDatagramSocket::~DelayedDatagramSocket() = default;

// --- Connect variants ---

int DelayedDatagramSocket::Connect(const IPEndPoint& address) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!state_->connected());
  // UDP "connect" is a local operation; actual network latency is modeled by
  // packet Write()/Read() delays.
  int rv = wrapped_socket_->Connect(address);
  state_->connect_result(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectUsingNetwork(handles::NetworkHandle network,
                                               const IPEndPoint& address) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!state_->connected());
  int rv = wrapped_socket_->ConnectUsingNetwork(network, address);
  state_->connect_result(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectUsingDefaultNetwork(
    const IPEndPoint& address) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!state_->connected());
  int rv = wrapped_socket_->ConnectUsingDefaultNetwork(address);
  state_->connect_result(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectAsync(const IPEndPoint& address,
                                        CompletionOnceCallback callback) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!state_->connected());
  int rv = wrapped_socket_->ConnectAsync(
      address, base::BindOnce(&DelayedDatagramSocket::OnConnectComplete,
                              weak_factory_.GetWeakPtr(), std::move(callback)));
  // A synchronous completion won't run OnConnectComplete, so record state
  // here.
  state_->connect_result(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectUsingNetworkAsync(
    handles::NetworkHandle network,
    const IPEndPoint& address,
    CompletionOnceCallback callback) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!state_->connected());
  int rv = wrapped_socket_->ConnectUsingNetworkAsync(
      network, address,
      base::BindOnce(&DelayedDatagramSocket::OnConnectComplete,
                     weak_factory_.GetWeakPtr(), std::move(callback)));
  state_->connect_result(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectUsingDefaultNetworkAsync(
    const IPEndPoint& address,
    CompletionOnceCallback callback) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!state_->connected());
  int rv = wrapped_socket_->ConnectUsingDefaultNetworkAsync(
      address, base::BindOnce(&DelayedDatagramSocket::OnConnectComplete,
                              weak_factory_.GetWeakPtr(), std::move(callback)));
  state_->connect_result(rv);
  return rv;
}

void DelayedDatagramSocket::OnConnectComplete(CompletionOnceCallback callback,
                                              int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  state_->connect_result(result);
  std::move(callback).Run(result);
}

// --- Read pipeline ---

int DelayedDatagramSocket::Read(IOBuffer* buffer,
                                int buffer_len,
                                CompletionOnceCallback callback) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!pending_read_callback_);
  CHECK(buffer);
  CHECK_GT(buffer_len, 0);

  if (!state_->connected()) {
    return ERR_SOCKET_NOT_CONNECTED;
  }

  EnsureInnerReadInFlight();
  const auto plan = state_->read_plan(NowMicros());
  if (plan.action == delayed_datagram::ReadAction::Packet) {
    return CopyFrontPacketInto(buffer, buffer_len);
  }

  pending_read_buffer_ = buffer;
  pending_read_buffer_len_ = buffer_len;
  pending_read_callback_ = std::move(callback);
  if (plan.action == delayed_datagram::ReadAction::Error) {
    // Even an already-known read error is delivered after Read() returns.
    base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE, base::BindOnce(&DelayedDatagramSocket::TryDeliverNextPacket,
                                  weak_factory_.GetWeakPtr()));
  } else if (plan.action == delayed_datagram::ReadAction::Timer) {
    StartDeliveryTimer(plan.delay_us);
  }
  return ERR_IO_PENDING;
}

void DelayedDatagramSocket::EnsureInnerReadInFlight()
    VALID_CONTEXT_REQUIRED(sequence_checker_) {
  while (state_->begin_read_ahead()) {
    int rv = wrapped_socket_->Read(
        inner_read_buffer_.get(), kInnerReadBufferSize,
        base::BindOnce(&DelayedDatagramSocket::OnInnerReadComplete,
                       weak_factory_.GetWeakPtr()));
    if (rv == ERR_IO_PENDING) {
      return;
    }
    ProcessInnerReadResult(rv);
  }
}

void DelayedDatagramSocket::OnInnerReadComplete(int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  ProcessInnerReadResult(result);
  EnsureInnerReadInFlight();
}

void DelayedDatagramSocket::ProcessInnerReadResult(int result)
    VALID_CONTEXT_REQUIRED(sequence_checker_) {
  if (result < 0) {
    if (state_->read_failed(result)) {
      TryDeliverNextPacket();
    }
    return;
  }

  const auto bytes =
      inner_read_buffer_->span().first(static_cast<size_t>(result));
  const auto tos = wrapped_socket_->GetLastTos();
  if (state_->receive(base::SpanToRustSlice(bytes), {tos.dscp, tos.ecn},
                      NowMicros())) {
    download_throttle_request_ = download_throttle_->RequestBytes(
        result,
        base::BindOnce(&DelayedDatagramSocket::OnDownloadThrottleGranted,
                       weak_factory_.GetWeakPtr()));
    return;
  }
  TryDeliverNextPacket();
}

void DelayedDatagramSocket::OnDownloadThrottleGranted() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  state_->grant_download(NowMicros());
  TryDeliverNextPacket();
  EnsureInnerReadInFlight();
}

void DelayedDatagramSocket::StartDeliveryTimer(int64_t delay_us)
    VALID_CONTEXT_REQUIRED(sequence_checker_) {
  deliver_timer_.Start(
      FROM_HERE, base::Microseconds(delay_us),
      base::BindOnce(&DelayedDatagramSocket::TryDeliverNextPacket,
                     weak_factory_.GetWeakPtr()));
}

void DelayedDatagramSocket::TryDeliverNextPacket() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (!pending_read_callback_) {
    return;
  }
  using delayed_datagram::ReadAction;
  const auto plan = state_->read_plan(NowMicros());
  if (plan.action == ReadAction::Wait) {
    return;
  }
  if (plan.action == ReadAction::Timer) {
    if (!deliver_timer_.IsRunning()) {
      StartDeliveryTimer(plan.delay_us);
    }
    return;
  }

  // Free the pending Read before copying and restarting the pump. A
  // synchronous inner Read may otherwise try to fulfill it again.
  auto buffer = std::move(pending_read_buffer_);
  const int len = std::exchange(pending_read_buffer_len_, 0);
  auto callback = std::move(pending_read_callback_);
  int result;
  if (plan.action == ReadAction::Packet) {
    deliver_timer_.Stop();
    result = CopyFrontPacketInto(buffer.get(), len);
  } else {
    result = state_->take_read_error();
  }
  base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE,
      base::BindOnce(&DelayedDatagramSocket::DispatchPendingCompletion,
                     weak_factory_.GetWeakPtr(), std::move(buffer),
                     std::move(callback), result));
}

void DelayedDatagramSocket::DispatchPendingCompletion(
    scoped_refptr<IOBuffer> /*keep_alive*/,
    CompletionOnceCallback callback,
    int result) {
  std::move(callback).Run(result);
}

int DelayedDatagramSocket::CopyFrontPacketInto(IOBuffer* dest_buffer,
                                               int dest_len)
    VALID_CONTEXT_REQUIRED(sequence_checker_) {
  CHECK_GT(dest_len, 0);
  const auto dest = dest_buffer->span().first(static_cast<size_t>(dest_len));
  const int result = state_->copy_packet({dest.data(), dest.size()});
  EnsureInnerReadInFlight();
  return result;
}

base::expected<DatagramsMetadata, Error> DelayedDatagramSocket::ReadMultiple(
    IOBuffer* buffer,
    size_t buffer_len,
    size_t max_message_size,
    base::OnceCallback<void(base::expected<DatagramsMetadata, Error>)>
        callback) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (!state_->connected()) {
    return base::unexpected(ERR_SOCKET_NOT_CONNECTED);
  }
  // Delegate to Read() via the emulator (crbug.com/515333601) so an active
  // QuicUseReadMultiple feature doesn't crash. Each emulated read still flows
  // through the per-packet delay pipeline (the emulator calls our Read()).
  // TODO(crbug.com/496616821): implement native batch reads through the
  // per-packet delay queue for higher fidelity.
  return read_multiple_emulator_.ReadMultiple(
      buffer, buffer_len, max_message_size, std::move(callback));
}

// --- Write pipeline ---

int DelayedDatagramSocket::Write(
    IOBuffer* buffer,
    int buffer_len,
    CompletionOnceCallback callback,
    const NetworkTrafficAnnotationTag& traffic_annotation) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(buffer);
  CHECK_GT(buffer_len, 0);
  // The underlying UDP sockets reject a null callback; require it here too
  // so the contract is uniform across the shaping and passthrough paths.
  CHECK(!callback.is_null());

  using delayed_datagram::WriteAction;
  const auto plan = state_->write_plan();
  switch (plan.action) {
    case WriteAction::Reject:
      return plan.error;
    case WriteAction::PassThrough:
      return wrapped_socket_->Write(buffer, buffer_len, std::move(callback),
                                    traffic_annotation);
    case WriteAction::Drop:
      // Report synchronous success when the queue is full, as for UDP loss.
      return buffer_len;
    case WriteAction::Queue:
      break;
  }

  const auto bytes = buffer->span().first(static_cast<size_t>(buffer_len));
  const size_t id =
      state_->enqueue_send(base::SpanToRustSlice(bytes), NowMicros());
  auto [entry, inserted] = send_metadata_.emplace(
      id, SendMetadata{MutableNetworkTrafficAnnotationTag(traffic_annotation),
                       current_socket_tag_,
                       {}});
  CHECK(inserted);
  if (upload_throttle_) {
    // Submit each packet immediately to preserve bottleneck FIFO pacing.
    entry->second.throttle_request = upload_throttle_->RequestBytes(
        buffer_len,
        base::BindOnce(&DelayedDatagramSocket::OnUploadThrottleGranted,
                       weak_factory_.GetWeakPtr(), id));
  }
  ScheduleNextWireSend();
  return buffer_len;
}

void DelayedDatagramSocket::ScheduleNextWireSend()
    VALID_CONTEXT_REQUIRED(sequence_checker_) {
  if (send_timer_.IsRunning()) {
    return;
  }
  const auto plan = state_->plan_send_timer(NowMicros());
  if (plan.should_start) {
    send_timer_.Start(FROM_HERE, base::Microseconds(plan.delay_us),
                      base::BindOnce(&DelayedDatagramSocket::DrainOneWireSend,
                                     weak_factory_.GetWeakPtr()));
  }
}

void DelayedDatagramSocket::OnUploadThrottleGranted(size_t id) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  send_metadata_.at(id).throttle_request =
      BandwidthThrottle::CancellationHandle();
  state_->grant_upload(id, NowMicros());
  ScheduleNextWireSend();
}

void DelayedDatagramSocket::DrainOneWireSend() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  auto send = state_->take_send();
  auto metadata = send_metadata_.extract(send.id);
  CHECK(!metadata.empty());
  if (send.apply_tos) {
    wrapped_socket_->SetTos(static_cast<DiffServCodePoint>(send.tos.dscp),
                            static_cast<EcnCodePoint>(send.tos.ecn));
  }
  wrapped_socket_->SetMsgConfirm(send.confirm);
  wrapped_socket_->ApplySocketTag(metadata.mapped().tag);

  auto buffer = base::MakeRefCounted<SendBuffer>(std::move(send.bytes));
  const int rv = wrapped_socket_->Write(
      buffer.get(), buffer->size(),
      base::BindOnce(&DelayedDatagramSocket::OnInnerWireSendComplete,
                     weak_factory_.GetWeakPtr()),
      NetworkTrafficAnnotationTag(metadata.mapped().annotation));
  if (rv != ERR_IO_PENDING) {
    OnInnerWireSendComplete(rv);
  }
}

void DelayedDatagramSocket::OnInnerWireSendComplete(int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (state_->finish_send(result)) {
    send_timer_.Stop();
    // Cancel outstanding grants so siblings sharing the link get the tokens.
    send_metadata_.clear();
    return;
  }
  ScheduleNextWireSend();
}

// --- Passthrough: Socket ---

int DelayedDatagramSocket::SetReceiveBufferSize(int32_t size) {
  return wrapped_socket_->SetReceiveBufferSize(size);
}

int DelayedDatagramSocket::SetSendBufferSize(int32_t size) {
  return wrapped_socket_->SetSendBufferSize(size);
}

// --- Passthrough: DatagramSocket ---

void DelayedDatagramSocket::Close() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  deliver_timer_.Stop();
  send_timer_.Stop();
  state_->close();
  pending_read_buffer_ = nullptr;
  pending_read_buffer_len_ = 0;
  pending_read_callback_.Reset();
  download_throttle_request_ = BandwidthThrottle::CancellationHandle();
  send_metadata_.clear();
  current_socket_tag_ = SocketTag();
  weak_factory_.InvalidateWeakPtrs();
  wrapped_socket_->Close();
}

int DelayedDatagramSocket::GetPeerAddress(IPEndPoint* address) const {
  return wrapped_socket_->GetPeerAddress(address);
}

int DelayedDatagramSocket::GetLocalAddress(IPEndPoint* address) const {
  return wrapped_socket_->GetLocalAddress(address);
}

void DelayedDatagramSocket::UseNonBlockingIO() {
  wrapped_socket_->UseNonBlockingIO();
}

int DelayedDatagramSocket::SetDoNotFragment() {
  return wrapped_socket_->SetDoNotFragment();
}

int DelayedDatagramSocket::SetRecvTos() {
  return wrapped_socket_->SetRecvTos();
}

// Each setter below does two things:
//   1. Updates the effective per-socket state so the *next* Write() snapshot
//      picks up the value the application had configured at the call site.
//   2. Forwards to the inner socket so its setsockopt() actually takes
//      effect and the call's return value (e.g. ERR_NOT_IMPLEMENTED on
//      platforms without TOS support) reaches the caller.
//
// DrainOneWireSend will re-apply the per-packet snapshot before each
// delayed wire send, so the inner socket's current state between Writes
// is unimportant for shaping. The forwarding here is purely for the
// setter's contract.

int DelayedDatagramSocket::SetTos(DiffServCodePoint dscp, EcnCodePoint ecn) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (!state_->connected()) {
    return ERR_SOCKET_NOT_CONNECTED;
  }
  if (!state_->shapes_upload()) {
    // Unshaped passthrough: Writes go straight to the inner socket, so
    // forward the mutation and only record effective state it accepted.
    int rv = wrapped_socket_->SetTos(dscp, ecn);
    if (rv != OK) {
      return rv;
    }
  }
  state_->configure_tos(dscp, ecn, dscp != DSCP_NO_CHANGE,
                        ecn != ECN_NO_CHANGE);
  return OK;
}

void DelayedDatagramSocket::SetMsgConfirm(bool confirm) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  state_->configure_confirm(confirm);
  // In shaping mode this is applied per packet by DrainOneWireSend from the
  // Write()-time snapshot; forwarding it now would instead mutate packets
  // already queued or in flight on the inner socket.
  if (!state_->shapes_upload()) {
    wrapped_socket_->SetMsgConfirm(confirm);
  }
}

const NetLogWithSource& DelayedDatagramSocket::NetLog() const {
  return wrapped_socket_->NetLog();
}

DscpAndEcn DelayedDatagramSocket::GetLastTos() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  // Return the TOS snapshotted for the *last packet delivered to the
  // consumer*, not the inner socket's current value (which would belong
  // to a read-ahead packet that hasn't been delivered yet).
  const auto tos = state_->last_tos();
  return {static_cast<DiffServCodePoint>(tos.dscp),
          static_cast<EcnCodePoint>(tos.ecn)};
}

// --- Passthrough: DatagramClientSocket ---

handles::NetworkHandle DelayedDatagramSocket::GetBoundNetwork() const {
  return wrapped_socket_->GetBoundNetwork();
}

void DelayedDatagramSocket::ApplySocketTag(const SocketTag& tag) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  current_socket_tag_ = tag;
  // See SetMsgConfirm(): in shaping mode the tag is applied per packet at
  // drain time, so it must not be forwarded while packets are queued or in
  // flight.
  if (!state_->shapes_upload()) {
    wrapped_socket_->ApplySocketTag(tag);
  }
}

void DelayedDatagramSocket::EnableRecvOptimization() {
  wrapped_socket_->EnableRecvOptimization();
}

int DelayedDatagramSocket::SetMulticastInterface(uint32_t interface_index) {
  return wrapped_socket_->SetMulticastInterface(interface_index);
}

void DelayedDatagramSocket::SetIOSNetworkServiceType(
    int ios_network_service_type) {
  wrapped_socket_->SetIOSNetworkServiceType(ios_network_service_type);
}

void DelayedDatagramSocket::RegisterQuicConnectionClosePayload(
    base::span<uint8_t> payload) {
  wrapped_socket_->RegisterQuicConnectionClosePayload(payload);
}

void DelayedDatagramSocket::UnregisterQuicConnectionClosePayload() {
  wrapped_socket_->UnregisterQuicConnectionClosePayload();
}

}  // namespace net
