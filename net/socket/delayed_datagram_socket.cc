// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/delayed_datagram_socket.h"

#include <memory>
#include <utility>

#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/task/sequenced_task_runner.h"
#include "base/thread_annotations.h"
#include "base/time/time.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/socket/delayed_datagram_socket.rs.h"

namespace net {

namespace {

using delayed_datagram_socket::ReadAction;
using delayed_datagram_socket::ReceiveAction;
using delayed_datagram_socket::WriteAction;

int64_t NowMicros() {
  return base::TimeTicks::Now().since_origin().InMicroseconds();
}

// Scratch buffer for inner UDP reads. Sized to comfortably hold a maximum
// UDP datagram.
constexpr int kInnerReadBufferSize = 64 * 1024;

}  // namespace

DelayedDatagramSocket::PendingSend::PendingSend() = default;
DelayedDatagramSocket::PendingSend::PendingSend(PendingSend&&) = default;
DelayedDatagramSocket::PendingSend&
DelayedDatagramSocket::PendingSend::operator=(PendingSend&&) = default;
DelayedDatagramSocket::PendingSend::~PendingSend() = default;

DelayedDatagramSocket::DelayedDatagramSocket(
    std::unique_ptr<DatagramClientSocket> socket,
    const DelayedSocketConfig& config,
    scoped_refptr<BandwidthThrottle> download_throttle,
    scoped_refptr<BandwidthThrottle> upload_throttle)
    : wrapped_socket_(std::move(socket)),
      download_throttle_(std::move(download_throttle)),
      upload_throttle_(std::move(upload_throttle)),
      pipeline_(delayed_datagram_socket::new_pipeline(
          config.rtt.InMicroseconds(),
          !!download_throttle_,
          !!upload_throttle_,
          {ERR_SOCKET_NOT_CONNECTED, ERR_MSG_TOO_BIG, ERR_NO_BUFFER_SPACE})),
      inner_read_buffer_(
          base::MakeRefCounted<IOBufferWithSize>(kInnerReadBufferSize)) {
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
  CHECK(!pipeline_->connected());
  // UDP "connect" is a local operation; actual network latency is modeled by
  // packet Write()/Read() delays.
  int rv = wrapped_socket_->Connect(address);
  pipeline_->did_connect(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectUsingNetwork(handles::NetworkHandle network,
                                               const IPEndPoint& address) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!pipeline_->connected());
  int rv = wrapped_socket_->ConnectUsingNetwork(network, address);
  pipeline_->did_connect(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectUsingDefaultNetwork(
    const IPEndPoint& address) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!pipeline_->connected());
  int rv = wrapped_socket_->ConnectUsingDefaultNetwork(address);
  pipeline_->did_connect(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectAsync(const IPEndPoint& address,
                                        CompletionOnceCallback callback) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!pipeline_->connected());
  int rv = wrapped_socket_->ConnectAsync(
      address, base::BindOnce(&DelayedDatagramSocket::OnConnectComplete,
                              weak_factory_.GetWeakPtr(), std::move(callback)));
  // A synchronous completion won't run OnConnectComplete, so record state
  // here.
  pipeline_->did_connect(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectUsingNetworkAsync(
    handles::NetworkHandle network,
    const IPEndPoint& address,
    CompletionOnceCallback callback) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!pipeline_->connected());
  int rv = wrapped_socket_->ConnectUsingNetworkAsync(
      network, address,
      base::BindOnce(&DelayedDatagramSocket::OnConnectComplete,
                     weak_factory_.GetWeakPtr(), std::move(callback)));
  pipeline_->did_connect(rv);
  return rv;
}

int DelayedDatagramSocket::ConnectUsingDefaultNetworkAsync(
    const IPEndPoint& address,
    CompletionOnceCallback callback) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!pipeline_->connected());
  int rv = wrapped_socket_->ConnectUsingDefaultNetworkAsync(
      address, base::BindOnce(&DelayedDatagramSocket::OnConnectComplete,
                              weak_factory_.GetWeakPtr(), std::move(callback)));
  pipeline_->did_connect(rv);
  return rv;
}

void DelayedDatagramSocket::OnConnectComplete(CompletionOnceCallback callback,
                                              int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  pipeline_->did_connect(result);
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

  // Reject reads on a socket that isn't connected before touching the inner
  // socket: an unopened OS UDP socket can trip a release CHECK in the
  // underlying read path. Note that after a fatal wire-write error this
  // deliberately discards any already-buffered received packets: the socket
  // is dead (see OnInnerWireSendComplete), so Reads fail from here on.
  if (!pipeline_->connected()) {
    return ERR_SOCKET_NOT_CONNECTED;
  }

  // All reads use read-ahead so each packet retains its own TOS snapshot.
  EnsureInnerReadInFlight();
  auto plan = pipeline_->plan_read(NowMicros(), /*consume_error=*/false);
  if (plan.action == ReadAction::Copy) {
    return CopyFrontPacketInto(buffer, buffer_len);
  }

  pending_read_buffer_ = buffer;
  pending_read_buffer_len_ = buffer_len;
  pending_read_callback_ = std::move(callback);
  if (plan.action == ReadAction::Error) {
    base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE, base::BindOnce(&DelayedDatagramSocket::TryDeliverNextPacket,
                                  weak_factory_.GetWeakPtr()));
  } else if (plan.action == ReadAction::Timer) {
    ArmDeliverTimer(plan.delay_us);
  }
  return ERR_IO_PENDING;
}

void DelayedDatagramSocket::EnsureInnerReadInFlight()
    VALID_CONTEXT_REQUIRED(sequence_checker_) {
  while (pipeline_->start_read()) {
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
  base::span<const uint8_t> data;
  DscpAndEcn tos = {DSCP_DEFAULT, ECN_DEFAULT};
  if (result >= 0) {
    data = inner_read_buffer_->span().first(static_cast<size_t>(result));
    tos = wrapped_socket_->GetLastTos();
  }
  const bool measure_arrival =
      result == 0 || (result > 0 && !download_throttle_);
  auto action =
      pipeline_->finish_read(measure_arrival ? NowMicros() : 0, result,
                             base::SpanToRustSlice(data), {tos.dscp, tos.ecn});
  switch (action) {
    case ReceiveAction::Wait:
      return;
    case ReceiveAction::Deliver:
      TryDeliverNextPacket();
      return;
    case ReceiveAction::Throttle:
      download_throttle_request_ = download_throttle_->RequestBytes(
          result,
          base::BindOnce(&DelayedDatagramSocket::OnDownloadThrottleGranted,
                         weak_factory_.GetWeakPtr()));
      return;
  }
}

void DelayedDatagramSocket::OnDownloadThrottleGranted() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  pipeline_->grant_download(NowMicros());
  TryDeliverNextPacket();
  EnsureInnerReadInFlight();
}

void DelayedDatagramSocket::ArmDeliverTimer(int64_t delay_us) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  deliver_timer_.Start(FROM_HERE, base::Microseconds(delay_us),
                       base::BindOnce(&DelayedDatagramSocket::OnDeliverTimer,
                                      weak_factory_.GetWeakPtr()));
}

void DelayedDatagramSocket::TryDeliverNextPacket() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (!pending_read_callback_) {
    return;
  }
  auto plan = pipeline_->plan_read(NowMicros(), /*consume_error=*/true);
  if (plan.action == ReadAction::Wait) {
    return;
  }
  if (plan.action == ReadAction::Timer) {
    if (!deliver_timer_.IsRunning()) {
      ArmDeliverTimer(plan.delay_us);
    }
    return;
  }

  // Release pending state before copying, since draining a slot can trigger
  // synchronous read-ahead and re-enter this method.
  scoped_refptr<IOBuffer> dest_buffer = std::move(pending_read_buffer_);
  const int dest_len = pending_read_buffer_len_;
  pending_read_buffer_len_ = 0;
  CompletionOnceCallback callback = std::move(pending_read_callback_);
  int result = plan.error;
  if (plan.action == ReadAction::Copy) {
    deliver_timer_.Stop();
    result = CopyFrontPacketInto(dest_buffer.get(), dest_len);
  }
  base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE,
      base::BindOnce(&DelayedDatagramSocket::DispatchPendingCompletion,
                     weak_factory_.GetWeakPtr(), std::move(dest_buffer),
                     std::move(callback), result));
}

void DelayedDatagramSocket::DispatchPendingCompletion(
    scoped_refptr<IOBuffer> /*keep_alive*/,
    CompletionOnceCallback callback,
    int result) {
  // `keep_alive` is intentionally unused - the parameter exists solely to
  // hold a reference to the consumer's IOBuffer across the posted-task hop
  // (per the Socket contract).
  std::move(callback).Run(result);
}

void DelayedDatagramSocket::OnDeliverTimer() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  TryDeliverNextPacket();
}

int DelayedDatagramSocket::CopyFrontPacketInto(IOBuffer* dest_buffer,
                                               int dest_len)
    VALID_CONTEXT_REQUIRED(sequence_checker_) {
  CHECK_GT(dest_len, 0);
  auto dest = dest_buffer->span().first(static_cast<size_t>(dest_len));
  int result = pipeline_->copy_packet({dest.data(), dest.size()});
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
  if (!pipeline_->connected()) {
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

  auto plan = pipeline_->plan_write();
  switch (plan.action) {
    case WriteAction::Error:
      return plan.error;
    case WriteAction::Passthrough:
      return wrapped_socket_->Write(buffer, buffer_len, std::move(callback),
                                    traffic_annotation);
    case WriteAction::Drop:
      return buffer_len;
    case WriteAction::Queue:
      break;
  }

  // Copy the bytes into an owned IOBuffer so the caller can release theirs
  // immediately. We always return synchronously below, so `callback` is
  // discarded - per the Socket contract, a sync return means the operation
  // has completed and no callback should fire.
  auto owned =
      base::MakeRefCounted<IOBufferWithSize>(static_cast<size_t>(buffer_len));
  owned->span().copy_from(
      buffer->span().first(static_cast<size_t>(buffer_len)));

  // Snapshot send-side per-packet state at Write() time so each packet hits
  // the wire with the DSCP/ECN/msg-confirm/socket-tag the application had
  // configured at the call site, even if the application changes those
  // values before the delayed send fires.
  PendingSend send;
  send.data = std::move(owned);
  send.data_len = buffer_len;
  send.annotation = MutableNetworkTrafficAnnotationTag(traffic_annotation);
  send.apply_tos = tos_configured_;
  send.dscp = effective_dscp_;
  send.ecn = effective_ecn_;
  send.msg_confirm = current_msg_confirm_;
  send.socket_tag = current_socket_tag_;

  // Queue every throttled packet immediately so that they compete for the
  // shared link without waiting for older packets to finish propagating.
  if (upload_throttle_) {
    pending_upload_throttle_requests_.push_back(upload_throttle_->RequestBytes(
        buffer_len,
        base::BindOnce(&DelayedDatagramSocket::OnUploadThrottleGranted,
                       weak_factory_.GetWeakPtr())));
  }
  pipeline_->queue_send(upload_throttle_ ? 0 : NowMicros());
  send_queue_.push_back(std::move(send));
  ScheduleNextWireSend();
  return buffer_len;
}

void DelayedDatagramSocket::ScheduleNextWireSend()
    VALID_CONTEXT_REQUIRED(sequence_checker_) {
  if (send_timer_.IsRunning()) {
    return;
  }
  const int64_t delay_us = pipeline_->next_send_delay(NowMicros());
  if (delay_us < 0) {
    return;
  }
  send_timer_.Start(FROM_HERE, base::Microseconds(delay_us),
                    base::BindOnce(&DelayedDatagramSocket::OnSendTimer,
                                   weak_factory_.GetWeakPtr()));
}

void DelayedDatagramSocket::OnUploadThrottleGranted() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  CHECK(!pending_upload_throttle_requests_.empty());
  pending_upload_throttle_requests_.pop_front();
  pipeline_->grant_upload(NowMicros());
  ScheduleNextWireSend();
}

void DelayedDatagramSocket::OnSendTimer() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  DrainOneWireSend();
}

void DelayedDatagramSocket::DrainOneWireSend()
    VALID_CONTEXT_REQUIRED(sequence_checker_) {
  if (!pipeline_->start_send()) {
    return;
  }
  CHECK(!send_queue_.empty());
  PendingSend send = std::move(send_queue_.front());
  send_queue_.pop_front();

  // Restore the per-packet sender-side state snapshot taken at Write()
  // time so each packet hits the wire with the DSCP/ECN/msg_confirm/tag
  // the application had configured at the call site, even if the
  // application has since mutated those values.
  //
  // `apply_tos` is set iff the application configured TOS at least once; the
  // snapshotted `dscp`/`ecn` are already resolved to concrete effective
  // values (no NO_CHANGE sentinels). Vanilla packets (apply_tos == false)
  // skip SetTos so we don't churn the inner socket's state.
  //
  // msg_confirm and SocketTag are *not* skipped on their defaults: `false`
  // and a default-constructed SocketTag are real states the inner socket
  // must be put into. Skipping them would leave a previous packet's
  // SetMsgConfirm(true) / non-default tag set on the inner socket, and a
  // subsequent packet that wants the default would silently inherit the
  // wrong state.
  if (send.apply_tos) {
    wrapped_socket_->SetTos(send.dscp, send.ecn);
  }
  wrapped_socket_->SetMsgConfirm(send.msg_confirm);
  wrapped_socket_->ApplySocketTag(send.socket_tag);

  // `send` (and with it our scoped_refptr) is destroyed at scope end even
  // when this write completes asynchronously; `wrapped_socket_` retains
  // `send.data` per the Socket contract (IOBuffers are reference-counted).
  int rv = wrapped_socket_->Write(
      send.data.get(), send.data_len,
      base::BindOnce(&DelayedDatagramSocket::OnInnerWireSendComplete,
                     weak_factory_.GetWeakPtr()),
      NetworkTrafficAnnotationTag(send.annotation));
  if (rv != ERR_IO_PENDING) {
    OnInnerWireSendComplete(rv);
  }
}

void DelayedDatagramSocket::OnInnerWireSendComplete(int result) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (!pipeline_->finish_send(result)) {
    // Dropping outstanding handles returns link capacity to sibling sockets.
    send_timer_.Stop();
    send_queue_.clear();
    pending_upload_throttle_requests_.clear();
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
  pipeline_->reset();
  send_queue_.clear();
  pending_read_buffer_ = nullptr;
  pending_read_buffer_len_ = 0;
  pending_read_callback_.Reset();
  download_throttle_request_ = BandwidthThrottle::CancellationHandle();
  pending_upload_throttle_requests_.clear();
  // Reset per-socket sender-side state so any (currently unsupported)
  // post-Close reuse of this wrapper would not leak the previous
  // session's TOS/tag/msg_confirm settings into the next one.
  tos_configured_ = false;
  effective_dscp_ = DSCP_DEFAULT;
  effective_ecn_ = ECN_DEFAULT;
  current_msg_confirm_ = false;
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
  if (!pipeline_->connected()) {
    return ERR_SOCKET_NOT_CONNECTED;
  }
  if (pipeline_->write_passthrough()) {
    // Unshaped passthrough: Writes go straight to the inner socket, so
    // forward the mutation and only record effective state it accepted.
    int rv = wrapped_socket_->SetTos(dscp, ecn);
    if (rv != OK) {
      return rv;
    }
  }
  // Shaping mode deliberately does NOT forward to the inner socket here.
  // Every queued packet snapshots the effective TOS at Write() time and
  // DrainOneWireSend applies that snapshot right before the packet's own
  // inner write, so a forward here could only mutate the TOS of an inner
  // write still in flight (a datagram the application sent under the
  // previous TOS).
  //
  // Resolve NO_CHANGE sentinels against the running effective state so a
  // later Write() snapshots the exact intended per-packet TOS. In particular
  // a partial sentinel like SetTos(DSCP_NO_CHANGE, explicit_ecn) leaves the
  // effective DSCP untouched instead of forwarding a sentinel that
  // DrainOneWireSend would resolve against stale inner state.
  if (dscp != DSCP_NO_CHANGE) {
    effective_dscp_ = dscp;
  }
  if (ecn != ECN_NO_CHANGE) {
    effective_ecn_ = ecn;
  }
  tos_configured_ = true;
  return OK;
}

void DelayedDatagramSocket::SetMsgConfirm(bool confirm) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  current_msg_confirm_ = confirm;
  // In shaping mode this is applied per packet by DrainOneWireSend from the
  // Write()-time snapshot; forwarding it now would instead mutate packets
  // already queued or in flight on the inner socket.
  if (pipeline_->write_passthrough()) {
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
  auto tos = pipeline_->last_tos();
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
  if (pipeline_->write_passthrough()) {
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
