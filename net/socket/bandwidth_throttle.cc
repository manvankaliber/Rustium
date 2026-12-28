// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/bandwidth_throttle.h"

#include <algorithm>
#include <utility>

#include "base/check.h"
#include "base/check_op.h"
#include "base/functional/bind.h"
#include "base/location.h"
#include "net/socket/socket_shaping.rs.h"

namespace net {
namespace {

int64_t NowMicros() {
  return base::TimeTicks::Now().since_origin().InMicroseconds();
}

}  // namespace

BandwidthThrottle::CancellationHandle::CancellationHandle() = default;

BandwidthThrottle::CancellationHandle::CancellationHandle(
    base::OnceClosure on_cancel)
    : on_cancel_(std::move(on_cancel)) {}

BandwidthThrottle::CancellationHandle::CancellationHandle(
    CancellationHandle&&) noexcept = default;

BandwidthThrottle::CancellationHandle&
BandwidthThrottle::CancellationHandle::operator=(
    CancellationHandle&& other) noexcept {
  if (this != &other) {
    Cancel();
    on_cancel_ = std::move(other.on_cancel_);
  }
  return *this;
}

BandwidthThrottle::CancellationHandle::~CancellationHandle() {
  Cancel();
}

void BandwidthThrottle::CancellationHandle::Cancel() {
  if (on_cancel_) {
    std::move(on_cancel_).Run();
  }
}

BandwidthThrottle::BandwidthThrottle(uint64_t throughput_bytes_per_sec,
                                     base::TimeDelta burst_duration)
    : bucket_(socket_shaping::new_bucket(throughput_bytes_per_sec,
                                         burst_duration.InSecondsF())) {
  CHECK_GT(throughput_bytes_per_sec, 0u);
  CHECK_GT(burst_duration, base::TimeDelta());
  sequence_checker_.DetachFromSequence();
}

BandwidthThrottle::~BandwidthThrottle() {
  CheckValidSequence();
}

uint64_t BandwidthThrottle::throughput_bytes_per_sec() const {
  CheckValidSequence();
  return bucket_->rate();
}

BandwidthThrottle::CancellationHandle BandwidthThrottle::RequestBytes(
    int bytes,
    ThrottleCallback callback) {
  CheckValidSequence();
  CHECK_GT(bytes, 0);
  CHECK(callback);

  const uint64_t id = bucket_->enqueue(bytes, NowMicros());
  CHECK(callbacks_.emplace(id, std::move(callback)).second);
  if (!bucket_->processing() && !drain_timer_.IsRunning()) {
    ScheduleDrainTimer();
  }
  return CancellationHandle(
      base::BindOnce(&BandwidthThrottle::OnCancellationHandleCancelled,
                     weak_factory_.GetWeakPtr(), id));
}

void BandwidthThrottle::OnCancellationHandleCancelled(uint64_t id) {
  CheckValidSequence();
  if (bucket_->cancel(id)) {
    drain_timer_.Stop();
    ScheduleDrainTimer();
  }
}

void BandwidthThrottle::CheckValidSequence() const {
  CHECK(sequence_checker_.CalledOnValidSequence());
}

void BandwidthThrottle::DropCancelledFrontRequests() {
  while (uint64_t id = bucket_->pop_cancelled()) {
    // Drop captures outside any Rust borrow or map operation. Their
    // destructors can themselves release cancellation handles.
    auto node = callbacks_.extract(id);
    CHECK(!node.empty());
  }
}

void BandwidthThrottle::ScheduleDrainTimer() {
  // Dropping cancelled callback captures can release the last external ref.
  scoped_refptr<BandwidthThrottle> self(this);
  DropCancelledFrontRequests();
  if (drain_timer_.IsRunning()) {
    return;
  }
  const double seconds = bucket_->bucket_wait(NowMicros());
  if (seconds < 0) {
    return;
  }
  base::TimeDelta delay;
  if (seconds > 0) {
    delay = std::max(base::Microseconds(1), base::Seconds(seconds));
  }
  drain_timer_.Start(FROM_HERE, delay,
                     base::BindOnce(&BandwidthThrottle::OnDrainTimer,
                                    weak_factory_.GetWeakPtr()));
}

void BandwidthThrottle::OnDrainTimer() {
  CheckValidSequence();
  scoped_refptr<BandwidthThrottle> self(this);
  bucket_->start_drain(NowMicros());
  for (;;) {
    DropCancelledFrontRequests();
    const uint64_t id = bucket_->admit();
    if (id == 0) {
      ScheduleDrainTimer();
      break;
    }
    auto node = callbacks_.extract(id);
    CHECK(!node.empty());
    // Rust has charged the tokens and popped the request before reentry.
    std::move(node.mapped()).Run();
  }
  bucket_->end_drain();
}

}  // namespace net
