// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_SOCKET_DELAYED_STREAM_SOCKET_H_
#define NET_SOCKET_DELAYED_STREAM_SOCKET_H_

#include <stdint.h>

#include <memory>
#include <optional>
#include <string>
#include <string_view>

#include "base/cancelable_callback.h"
#include "base/containers/flat_set.h"
#include "base/memory/scoped_refptr.h"
#include "base/memory/weak_ptr.h"
#include "base/time/time.h"
#include "base/timer/timer.h"
#include "net/base/completion_once_callback.h"
#include "net/base/net_export.h"
#include "net/socket/bandwidth_throttle.h"
#include "net/socket/delayed_socket_config.h"
#include "net/socket/stream_socket.h"
#include "net/traffic_annotation/network_traffic_annotation.h"
#include "third_party/rust/cxx/v1/cxx.h"

namespace net {

class BandwidthThrottle;
class IOBuffer;
class IPEndPoint;

namespace delayed_stream_socket {
struct Pipeline;
struct WritePlan;
}  // namespace delayed_stream_socket

// A StreamSocket wrapper that introduces realistic socket-level network delay
// using an Intermediate Bottleneck Buffer model.
//
// ---- Architecture ----
//
// For READS (download):
//   OS Socket --read--> [Download buffer] --pull--> Consumer
//
//   Data is eagerly drained from the OS socket into a fixed-size intermediate
//   buffer. Each chunk is tagged with TimeAvailable = now + half_RTT. If
//   download throughput is finite, bytes remain in the buffer until the shared
//   BandwidthThrottle grants capacity. When the buffer fills, we stop reading
//   from the OS socket; this shrinks the TCP receive window and creates
//   natural backpressure that propagates to the sender, faithfully modeling a
//   slow link. Once the inner socket closes and all buffered read-ahead has
//   been delivered, Read() reports EOF by returning 0 exactly once (and any
//   inner error thereafter), matching the Socket contract.
//
// For WRITES (upload):
//   Producer --push--> [Upload buffer] --write--> OS Socket
//
//   Application writes are accepted into a fixed-size buffer. Each chunk is
//   tagged with TimeAvailable = now + half_RTT. If upload throughput is finite,
//   bytes remain in the buffer until the shared BandwidthThrottle grants
//   capacity, and only then are written to the OS socket. When the buffer
//   fills, Write() returns ERR_IO_PENDING until space is available; this
//   throttles the application at the source, preventing data from hitting the
//   OS send buffer at line rate.
//
// ---- Latency model ----
//
// - Connect() completion is delayed by one full RTT (TCP SYN + SYN-ACK).
//   When `latency` is positive, Connect() always returns ERR_IO_PENDING and
//   posts the result after one RTT, even when the wrapped socket completes
//   synchronously (including the StreamSocket::Connect contract clause that
//   re-Connect on an already-connected socket returns OK synchronously).
//   This deliberate drift makes the latency model uniform regardless of the
//   wrapped socket's state.
// - Every chunk entering the download buffer is tagged with half-RTT latency.
// - Every chunk entering the upload buffer is tagged with half-RTT latency.
// - Bandwidth limiting is handled by shared BandwidthThrottles, so bytes stay
//   in the per-socket buffers until the shared link grants capacity.
//   Finite stream throughput requires a shared throttle.
//
// When the inner socket completes synchronously but delay must be applied, the
// result is converted to asynchronous (ERR_IO_PENDING is returned and the
// callback is posted after the delay).
//
// Note: the read-ahead loop is *not* started by Connect(); it kicks off on
// the first Read(). Consumers that connect without ever calling Read() will
// leave bytes sitting in the kernel buffer until they do, mirroring the
// behavior of DelayedDatagramSocket.
//
// ---- Scope limitations ----
//
// - Read() and Write() synchronously return ERR_SOCKET_NOT_CONNECTED when
//   the inner socket is not connected. This is tighter than the plain
//   Socket contract (which would allow ERR_IO_PENDING followed by an
//   async error) so callers don't wait on an operation that cannot
//   complete. Buffered read-ahead bytes still drain after the inner has
//   closed; the check gates on the download buffer being empty for that
//   reason.
// - When both `latency == 0` and the corresponding shared throttle is
//   null, Read/Write become pure passthroughs to the inner socket: no
//   read-ahead loop, no BottleneckBuffer usage in that direction, no
//   annotation queue, and no wrapper-owned callback trampoline. This is
//   the wrapper's "off" state for a given direction; the shared
//   BandwidthThrottle wiring is what turns shaping on.
// - Inner-Write errors on already-committed bytes from a synchronous
//   partial-accept Write are silently dropped: the caller has already
//   seen a positive sync return, so there is no pending completion
//   callback to fire. The consumer discovers the failure on its next
//   Write attempt (which surfaces ERR_SOCKET_NOT_CONNECTED when the
//   inner has disconnected).
// - Disconnect() drops any upload bytes still held in the delay buffer that
//   have not yet been written to the OS socket. With a plain TCPClientSocket,
//   bytes accepted by Write() before Disconnect() are usually still delivered
//   to the remote host; DelayedStreamSocket cannot make that guarantee for
//   still-delayed bytes because they never reached the kernel. Faithfully
//   modeling in-flight delivery would be disproportionately complex and does
//   not matter for the client protocols we use, so we simply drop them.
class NET_EXPORT DelayedStreamSocket : public StreamSocket {
 public:
  // `download_throttle` and `upload_throttle` may be null only when the
  // corresponding throughput is unlimited. Finite stream throughput is
  // enforced by these shared throttles.
  DelayedStreamSocket(std::unique_ptr<StreamSocket> stream_socket,
                      const DelayedSocketConfig& config,
                      scoped_refptr<BandwidthThrottle> download_throttle,
                      scoped_refptr<BandwidthThrottle> upload_throttle);

  DelayedStreamSocket(const DelayedStreamSocket&) = delete;
  DelayedStreamSocket& operator=(const DelayedStreamSocket&) = delete;

  ~DelayedStreamSocket() override;

  // Socket implementation:
  int Read(IOBuffer* buffer,
           int buffer_len,
           CompletionOnceCallback callback) override;
  int ReadIfReady(IOBuffer* buffer,
                  int buffer_len,
                  CompletionOnceCallback callback) override;
  int CancelReadIfReady() override;
  int Write(IOBuffer* buffer,
            int buffer_len,
            CompletionOnceCallback callback,
            const NetworkTrafficAnnotationTag& traffic_annotation) override;
  int SetReceiveBufferSize(int32_t size) override;
  int SetSendBufferSize(int32_t size) override;
  void SetDnsAliases(base::flat_set<std::string> aliases) override;
  const base::flat_set<std::string>& GetDnsAliases() const override;

  // StreamSocket implementation:
  int Connect(CompletionOnceCallback callback) override;
  void Disconnect() override;
  bool IsConnected() const override;
  bool IsConnectedAndIdle() const override;
  int GetPeerAddress(IPEndPoint* address) const override;
  int GetLocalAddress(IPEndPoint* address) const override;
  const NetLogWithSource& NetLog() const override;
  bool WasEverUsed() const override;
  NextProto GetNegotiatedProtocol() const override;
  bool GetSSLInfo(SSLInfo* ssl_info) override;
  int64_t GetTotalReceivedBytes() const override;
  void ApplySocketTag(const SocketTag& tag) override;
  void SetBeforeConnectCallback(
      const BeforeConnectCallback& before_connect_callback) override;
  int ConfirmHandshake(CompletionOnceCallback callback) override;
  std::optional<std::string_view> GetPeerApplicationSettings() const override;
  void GetSSLCertRequestInfo(
      SSLCertRequestInfo* cert_request_info) const override;

 private:
  // Runs `callback` with `result` once the modelled connect RTT elapses.
  // `connect_started` is the time Connect() was entered; the delay applied
  // is `config_.rtt` minus the time the inner connect already consumed
  // (clamped at zero), so the total modelled connect latency is one RTT.
  void ScheduleConnectCompletion(CompletionOnceCallback callback,
                                 base::TimeTicks connect_started,
                                 int result);
  // Fires when the connect timer elapses; clears `connect_pending_`
  // then runs the consumer's Connect completion callback.
  void OnConnectTimerFired(CompletionOnceCallback callback, int result);

  // Native timers and posted notifications for the two Rust byte queues.
  void ScheduleBufferTimer(bool upload, bool fired = false);
  void OnBufferTimer(bool upload);
  void DidPull(bool upload, int bytes, bool space_available);

  bool IsReadPassthrough() const;
  int ReadShaped(IOBuffer* buffer,
                 int buffer_len,
                 CompletionOnceCallback callback,
                 bool readiness_only);
  void MaybeStartInnerRead();
  int ReadIntoCaller(IOBuffer* buffer, int buffer_len);
  void CompleteRead(int result);
  void CompleteReadIfReady(int result);

  // Posted via a WeakPtr binding so Disconnect()/dtor cancels pending
  // completions per the Socket contract. `keep_alive` keeps the caller's
  // IOBuffer alive for the duration of the pending completion (per the
  // Socket contract); pass an empty refptr when no IOBuffer is involved
  // (Write or ReadIfReady). The parameter is intentionally unused in the
  // body; it exists solely for its lifetime side effect.
  // Passthrough-completion trampoline: sets `was_ever_used_` on positive
  // results, then forwards the result to the consumer's callback. Used
  // by the Read/ReadIfReady/Write passthrough paths so an async positive
  // completion at the inner socket propagates to the wrapper's
  // WasEverUsed() bit.
  void DidCompletePassthroughIO(CompletionOnceCallback callback, int result);
  void DispatchPendingCompletion(scoped_refptr<IOBuffer> keep_alive,
                                 CompletionOnceCallback callback,
                                 int result);
  void StartInnerRead(bool allow_while_throttled = false);
  void OnInnerReadComplete(int result);
  void ProcessInnerReadResult(int result);
  void OnDownloadSpaceAvailable();
  void TryFulfillRead();
  void OnDownloadThrottleReady(int granted_bytes);

  int PushUpload(IOBuffer* buffer, int buffer_len, int32_t annotation);
  void MaybeDrainUploadBuffer(int granted_bytes = 0);
  delayed_stream_socket::WritePlan PrepareUpload(int granted_bytes);
  void RunUpload(delayed_stream_socket::WritePlan plan);
  void OnInnerWriteComplete(int result);
  void CompleteWrite(int result);
  void OnUploadThrottleReady(int granted_bytes);
  void OnUploadDataReady();
  void OnUploadSpaceAvailable();

  // ---- State ----
  std::unique_ptr<StreamSocket> wrapped_socket_;
  const DelayedSocketConfig config_;
  scoped_refptr<BandwidthThrottle> download_throttle_;
  scoped_refptr<BandwidthThrottle> upload_throttle_;

  rust::Box<delayed_stream_socket::Pipeline> pipeline_;
  base::OneShotTimer download_timer_;
  base::OneShotTimer upload_timer_;
  scoped_refptr<IOBuffer> inner_read_buffer_;
  scoped_refptr<IOBuffer> inner_write_buffer_;

  // Prevent a synchronous completion from recursively entering the read pump.
  bool processing_inner_read_ = false;

  // Pending Read state.
  scoped_refptr<IOBuffer> pending_read_buffer_;
  int pending_read_buffer_len_ = 0;
  CompletionOnceCallback pending_read_callback_;

  // Pending ReadIfReady state (no IOBuffer per contract).
  CompletionOnceCallback pending_read_if_ready_callback_;
  // Wraps the posted completion of `pending_read_if_ready_callback_` so
  // CancelReadIfReady() can cancel it even after CompleteReadIfReady() has
  // moved the callback into a posted-task closure. Without this the
  // consumer's callback could still fire after CancelReadIfReady() returns,
  // violating the Socket::CancelReadIfReady() contract.
  base::CancelableOnceClosure pending_read_if_ready_dispatch_;

  // Cancellation handle for the in-flight download RequestBytes() call.
  // Held so that destroying this socket cancels the request; otherwise
  // the pending request would charge tokens against the shared throttle,
  // then run a callback bound to an invalidated WeakPtr (no-op).
  // Cancellation releases the tokens to live sockets sharing the link.
  BandwidthThrottle::CancellationHandle download_throttle_cancellation_;

  // Annotation for the caller's write while it waits for upload buffer space.
  MutableNetworkTrafficAnnotationTag stashed_write_annotation_;

  // Pending Write state.
  CompletionOnceCallback pending_write_callback_;
  scoped_refptr<IOBuffer> pending_write_buffer_;
  int pending_write_buffer_len_ = 0;

  // See `download_throttle_cancellation_`.
  BandwidthThrottle::CancellationHandle upload_throttle_cancellation_;

  // Connect timer.
  base::OneShotTimer connect_timer_;

  // True from the moment `Connect()` is entered until the consumer's
  // Connect completion callback fires. Guards against re-entrant
  // `Connect()` and against `IsConnected()`/`IsConnectedAndIdle()`
  // reporting connected while the wrapped socket has already completed
  // its own Connect but our latency callback has not yet been
  // delivered. Subsumes (and is strictly wider than) the
  // `connect_timer_.IsRunning()` check.
  bool connect_pending_ = false;

  // Per `StreamSocket::WasEverUsed`, this tracks whether our own Read /
  // ReadIfReady / Write methods have ever *positively completed* (returned
  // >0 sync, or fired their consumer callback with >0). Matches the
  // TCPClientSocket convention: a Read that returns ERR_IO_PENDING or
  // fails does not flip this. Reset on reconnect via
  // `previously_disconnected_`, also matching TCPClientSocket.
  bool was_ever_used_ = false;
  // Set to true by `Disconnect()`; consumed by the next `Connect()` to
  // reset `was_ever_used_` (so a Disconnect-then-Connect cycle reports
  // per-session usage, not lifetime usage). Follows TCPClientSocket.
  bool previously_disconnected_ = false;

  // An inner write failure invalidates upload buffer notifications only.
  base::WeakPtrFactory<DelayedStreamSocket> upload_buffer_weak_factory_{this};
  base::WeakPtrFactory<DelayedStreamSocket> weak_factory_{this};
};

}  // namespace net

#endif  // NET_SOCKET_DELAYED_STREAM_SOCKET_H_
