// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_SOCKET_DELAYED_DATAGRAM_SOCKET_H_
#define NET_SOCKET_DELAYED_DATAGRAM_SOCKET_H_

#include <cstdint>
#include <map>
#include <memory>

#include "base/containers/span.h"
#include "base/memory/scoped_refptr.h"
#include "base/memory/weak_ptr.h"
#include "base/sequence_checker.h"
#include "base/thread_annotations.h"
#include "base/time/time.h"
#include "base/timer/timer.h"
#include "net/base/completion_once_callback.h"
#include "net/base/net_export.h"
#include "net/socket/bandwidth_throttle.h"
#include "net/socket/datagram_client_socket.h"
#include "net/socket/delayed_socket_config.h"
#include "net/socket/diff_serv_code_point.h"
#include "net/socket/read_multiple_emulator.h"
#include "net/socket/socket_tag.h"
#include "net/traffic_annotation/network_traffic_annotation.h"
#include "third_party/rust/cxx/v1/cxx.h"

namespace net {

namespace delayed_datagram {
struct State;
}

class IOBuffer;
class IPEndPoint;

// A DatagramClientSocket wrapper that introduces socket-level network delay.
// Wraps an existing DatagramClientSocket and adds configurable latency and
// bandwidth constraints to Read() and Write() operations.
//
// ---- Read pipeline ----
//
// A continuous read-ahead loop drains packets from the inner socket. Each
// packet is admitted through the shared download `BandwidthThrottle` (if
// one is configured) before being tagged with
// `ready_at = throttle_grant + half_RTT`; with no throttle (i.e. unlimited
// download throughput), `ready_at = arrival + half_RTT`, where `arrival` is
// when the wrapper observes the inner Read complete (after the kernel and a
// task hop) - used as a surrogate for actual wire-arrival time. A caller Read()
// either delivers the front packet synchronously if it is ready, or stashes
// the caller's IOBuffer and callback and waits for the front packet's
// ready_at deadline. Packets arriving at the bottleneck simultaneously are
// thus serialized at the link rate (each takes its own size/rate of wire
// time), and only the propagation delay (half-RTT) is added on top - the
// same model as a real bottleneck link.
//
// ---- Write pipeline ----
//
// In shaping mode Write() returns synchronously with the byte count it
// accepted, never ERR_IO_PENDING. (In the unshaped passthrough mode -
// `rtt == 0` and no upload throttle - Write() instead forwards the inner
// socket's result verbatim, which may be ERR_IO_PENDING.) Internally the
// packet is copied into a send queue and a
// `BandwidthThrottle::RequestBytes()` is issued for it immediately, so all
// queued packets compete for tokens on the shared link in parallel and
// the throttle's FIFO serializes their admissions at the link rate. When
// the admission fires, the packet's `send_at = grant_time + half-RTT` is
// recorded and the inner Write is submitted at that time. Returning
// synchronously avoids the QuicChromiumPacketWriter "write-blocked" state
// that would otherwise serialize outbound packets at one per-RTT and
// collapse upload throughput. When `upload_throttle_` is null (i.e.
// unlimited upload throughput), each packet's only delay is half-RTT
// from its own Write() time. The send queue is bounded by
// `kMaxQueuedSendPackets`; overflowing Write()s are dropped while still
// reporting success - see "Scope limitations" below.
//
// ---- Latency model ----
//
// - Every Read() pays half-RTT + size/throughput.
// - Every Write() pays half-RTT + size/throughput.
// - All Connect() variants pass through (UDP "connect" is local socket setup;
//   actual network latency emerges from the first Write/Read exchange).
//
// A QUIC 1-RTT handshake naturally emerges:
//   Write(ClientHello) [half-RTT] + Read(ServerHello) [half-RTT] = 1 RTT
//
// Note: the read-ahead loop is *not* started by Connect(); it kicks off on
// the first Read(). This matches QUIC, which immediately issues a continuous
// Read loop after connecting, but consumers that connect without ever
// calling Read() will leave packets sitting in the kernel buffer.
//
// ---- Scope limitations ----
//
// - Inner-Write errors after the wrapper's synchronous success are treated
//   as ordinary UDP loss when they are per-packet (ERR_MSG_TOO_BIG) or
//   transient (ERR_NO_BUFFER_SPACE): the packet is dropped silently. Any
//   other error is fatal: the socket latches dead, the queue is discarded,
//   and the error is surfaced by the next Write() so consumers (e.g. QUIC's
//   write-error handling) observe persistent failures; Reads then fail with
//   ERR_SOCKET_NOT_CONNECTED. Shaped writes issued while not connected are
//   likewise rejected up front with ERR_SOCKET_NOT_CONNECTED rather than
//   enqueued (see Write()).
// - Zero-length datagrams are delivered as a Read() return of 0 - a valid
//   empty datagram. Datagram sockets have no close/EOF semantics, so 0 is
//   unambiguous here.
// - When the send queue saturates (more than `kMaxQueuedSendPackets`
//   in-flight at once), additional Write()s are dropped: the wrapper
//   returns the byte count (synchronous success) but does not enqueue or
//   transmit the packet. This is a deliberate trade-off - the alternatives
//   are fabricating ERR_WOULD_BLOCK (which QUIC has no way to handle for a
//   single datagram) or unbounded memory growth on a buggy sender.
//   Dropping matches UDP's normal loss model and avoids ever issuing a
//   second concurrent inner Write (which a real UDP socket forbids). QUIC
//   treats the drop as ordinary packet loss.
// - ReadMultiple delegates to Read() via ReadMultipleEmulator
//   (crbug.com/515333601) so an active QuicUseReadMultiple feature does
//   not crash; each emulated read still flows through the per-packet delay
//   pipeline. A native batched implementation can replace this later.
class NET_EXPORT DelayedDatagramSocket : public DatagramClientSocket {
 public:
  // `download_throttle` and `upload_throttle` may be null only when the
  // corresponding throughput is unlimited. Finite UDP throughput is
  // enforced by these shared throttles, allowing multiple sockets in a
  // throttling profile to coordinate bandwidth on the same simulated
  // link. This matches DelayedStreamSocket's invariant.
  DelayedDatagramSocket(std::unique_ptr<DatagramClientSocket> socket,
                        const DelayedSocketConfig& config,
                        scoped_refptr<BandwidthThrottle> download_throttle,
                        scoped_refptr<BandwidthThrottle> upload_throttle);

  DelayedDatagramSocket(const DelayedDatagramSocket&) = delete;
  DelayedDatagramSocket& operator=(const DelayedDatagramSocket&) = delete;

  ~DelayedDatagramSocket() override;

  // Socket implementation:
  int Read(IOBuffer* buffer,
           int buffer_len,
           CompletionOnceCallback callback) override;
  // Delegates to Read() via ReadMultipleEmulator (crbug.com/515333601) so an
  // active QuicUseReadMultiple feature does not crash. Each emulated read
  // still flows through the per-packet delay pipeline; a native batched
  // implementation can replace this later.
  base::expected<DatagramsMetadata, Error> ReadMultiple(
      IOBuffer* buffer,
      size_t buffer_len,
      size_t max_message_size,
      base::OnceCallback<void(base::expected<DatagramsMetadata, Error>)>
          callback) override;
  int Write(IOBuffer* buffer,
            int buffer_len,
            CompletionOnceCallback callback,
            const NetworkTrafficAnnotationTag& traffic_annotation) override;
  int SetReceiveBufferSize(int32_t size) override;
  int SetSendBufferSize(int32_t size) override;

  // DatagramSocket implementation:
  void Close() override;
  int GetPeerAddress(IPEndPoint* address) const override;
  int GetLocalAddress(IPEndPoint* address) const override;
  void UseNonBlockingIO() override;
  int SetDoNotFragment() override;
  int SetRecvTos() override;
  int SetTos(DiffServCodePoint dscp, EcnCodePoint ecn) override;
  void SetMsgConfirm(bool confirm) override;
  const NetLogWithSource& NetLog() const override;
  DscpAndEcn GetLastTos() const override;

  // DatagramClientSocket implementation:
  int Connect(const IPEndPoint& address) override;
  int ConnectUsingNetwork(handles::NetworkHandle network,
                          const IPEndPoint& address) override;
  int ConnectUsingDefaultNetwork(const IPEndPoint& address) override;
  int ConnectAsync(const IPEndPoint& address,
                   CompletionOnceCallback callback) override;
  int ConnectUsingNetworkAsync(handles::NetworkHandle network,
                               const IPEndPoint& address,
                               CompletionOnceCallback callback) override;
  int ConnectUsingDefaultNetworkAsync(const IPEndPoint& address,
                                      CompletionOnceCallback callback) override;
  handles::NetworkHandle GetBoundNetwork() const override;
  void ApplySocketTag(const SocketTag& tag) override;
  void EnableRecvOptimization() override;
  int SetMulticastInterface(uint32_t interface_index) override;
  void SetIOSNetworkServiceType(int ios_network_service_type) override;
  void RegisterQuicConnectionClosePayload(base::span<uint8_t> payload) override;
  void UnregisterQuicConnectionClosePayload() override;

 private:
  // Native-only payload attached to a send owned by the Rust scheduler.
  struct SendMetadata {
    MutableNetworkTrafficAnnotationTag annotation;
    SocketTag tag;
    BandwidthThrottle::CancellationHandle throttle_request;
  };

  // Async-connect completion trampoline: records the connected state on an OK
  // result, then runs the consumer's callback.
  void OnConnectComplete(CompletionOnceCallback callback, int result);

  void EnsureInnerReadInFlight() VALID_CONTEXT_REQUIRED(sequence_checker_);
  void OnInnerReadComplete(int result);
  void ProcessInnerReadResult(int result)
      VALID_CONTEXT_REQUIRED(sequence_checker_);
  void OnDownloadThrottleGranted();
  void TryDeliverNextPacket();
  void StartDeliveryTimer(int64_t delay_us)
      VALID_CONTEXT_REQUIRED(sequence_checker_);
  // Keep the caller's IOBuffer alive until the weak callback runs or is
  // dropped.
  void DispatchPendingCompletion(scoped_refptr<IOBuffer> keep_alive,
                                 CompletionOnceCallback callback,
                                 int result);
  int CopyFrontPacketInto(IOBuffer* dest_buffer, int dest_len)
      VALID_CONTEXT_REQUIRED(sequence_checker_);

  void ScheduleNextWireSend() VALID_CONTEXT_REQUIRED(sequence_checker_);
  void OnUploadThrottleGranted(size_t id);
  void DrainOneWireSend();
  void OnInnerWireSendComplete(int result);

  const std::unique_ptr<DatagramClientSocket> wrapped_socket_;
  const scoped_refptr<BandwidthThrottle> download_throttle_;
  const scoped_refptr<BandwidthThrottle> upload_throttle_;
  const scoped_refptr<IOBuffer> inner_read_buffer_;
  rust::Box<delayed_datagram::State> state_
      GUARDED_BY_CONTEXT(sequence_checker_);

  scoped_refptr<IOBuffer> pending_read_buffer_
      GUARDED_BY_CONTEXT(sequence_checker_);
  int pending_read_buffer_len_ GUARDED_BY_CONTEXT(sequence_checker_) = 0;
  CompletionOnceCallback pending_read_callback_
      GUARDED_BY_CONTEXT(sequence_checker_);
  base::OneShotTimer deliver_timer_ GUARDED_BY_CONTEXT(sequence_checker_);
  BandwidthThrottle::CancellationHandle download_throttle_request_
      GUARDED_BY_CONTEXT(sequence_checker_);

  SocketTag current_socket_tag_ GUARDED_BY_CONTEXT(sequence_checker_);
  std::map<size_t, SendMetadata> send_metadata_
      GUARDED_BY_CONTEXT(sequence_checker_);
  base::OneShotTimer send_timer_ GUARDED_BY_CONTEXT(sequence_checker_);

  // Emulates ReadMultiple() by delegating to Read(); see crbug.com/515333601.
  ReadMultipleEmulator read_multiple_emulator_
      GUARDED_BY_CONTEXT(sequence_checker_){this};

  SEQUENCE_CHECKER(sequence_checker_);

  base::WeakPtrFactory<DelayedDatagramSocket> weak_factory_{this};
};

}  // namespace net

#endif  // NET_SOCKET_DELAYED_DATAGRAM_SOCKET_H_
