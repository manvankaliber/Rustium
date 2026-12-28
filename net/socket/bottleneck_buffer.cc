// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/bottleneck_buffer.h"

#include <algorithm>
#include <limits>
#include <utility>

#include "base/check.h"
#include "base/check_op.h"
#include "base/containers/span_rust.h"
#include "base/functional/bind.h"
#include "base/location.h"
#include "base/task/sequenced_task_runner.h"
#include "net/socket/socket_shaping.rs.h"

namespace net {
namespace {

int64_t TicksMicros(base::TimeTicks ticks) {
  return ticks.since_origin().InMicroseconds();
}

}  // namespace

size_t BottleneckBuffer::BdpCapacity(uint64_t throughput_bytes_per_sec,
                                     base::TimeDelta one_way_latency) {
  return socket_shaping::bdp_capacity(throughput_bytes_per_sec,
                                      one_way_latency.InSecondsF(),
                                      kDefaultCapacity, kMinCapacity);
}

BottleneckBuffer::BottleneckBuffer(base::TimeDelta one_way_latency,
                                   size_t capacity)
    : one_way_latency_(one_way_latency),
      buffer_(socket_shaping::new_buffer(capacity)) {
  CHECK_GT(capacity, 0u);
  CHECK_GE(one_way_latency_, base::TimeDelta());
  sequence_checker_.DetachFromSequence();
}

BottleneckBuffer::~BottleneckBuffer() {
  CheckValidSequence();
}

int BottleneckBuffer::Push(base::span<const uint8_t> data, Mode mode) {
  CheckValidSequence();
  const base::TimeTicks now = base::TimeTicks::Now();
  const base::TimeTicks available =
      one_way_latency_.is_positive() ? now + one_way_latency_ : now;
  const int result =
      buffer_->push(base::SpanToRustSlice(data), mode == Mode::kDatagram,
                    TicksMicros(available));
  if (result > 0) {
    ScheduleDrainTimer();
  }
  return result;
}

int BottleneckBuffer::Pull(base::span<uint8_t> dest, Mode mode) {
  CheckValidSequence();
  const auto result = buffer_->plan_pull(dest.size(), mode == Mode::kDatagram,
                                         TicksMicros(base::TimeTicks::Now()));
  if (result.bytes > 0) {
    auto output = dest.first(static_cast<size_t>(result.bytes));
    while (!output.empty()) {
      size_t count;
      {
        const auto front = buffer_->front();
        count = std::min(output.size(), front.size());
        CHECK_GT(count, 0u);
        output.take_first(count).copy_from(
            base::span<const uint8_t>(front).first(count));
      }
      buffer_->consume(count);
    }
  }
  if (result.space_available) {
    PostSpaceAvailable();
  }
  if (result.schedule) {
    ScheduleDrainTimer();
  }
  return result.bytes;
}

size_t BottleneckBuffer::buffered_bytes() const {
  CheckValidSequence();
  return buffer_->buffered();
}

bool BottleneckBuffer::empty() const {
  return buffered_bytes() == 0;
}

bool BottleneckBuffer::full() const {
  return free_space() == 0;
}

size_t BottleneckBuffer::free_space() const {
  CheckValidSequence();
  return buffer_->free_space();
}

size_t BottleneckBuffer::capacity() const {
  CheckValidSequence();
  return buffer_->capacity();
}

bool BottleneckBuffer::has_ready_data() const {
  return GetReadyBytesAtFront(std::numeric_limits<size_t>::max()) != 0;
}

size_t BottleneckBuffer::GetReadyBytesAtFront(size_t max_bytes) const {
  CheckValidSequence();
  return buffer_->ready_bytes(TicksMicros(base::TimeTicks::Now()), max_bytes);
}

void BottleneckBuffer::SetCallbacks(DataReadyCallback data_ready_cb,
                                    SpaceAvailableCallback space_available_cb) {
  CheckValidSequence();
  CHECK(data_ready_cb);
  CHECK(space_available_cb);
  data_ready_cb_ = std::move(data_ready_cb);
  space_available_cb_ = std::move(space_available_cb);
  if (has_ready_data()) {
    PostDataReady();
  }
}

void BottleneckBuffer::Reset() {
  CheckValidSequence();
  buffer_->reset();
  drain_timer_.Stop();
}

void BottleneckBuffer::CheckValidSequence() const {
  CHECK(sequence_checker_.CalledOnValidSequence());
}

void BottleneckBuffer::ScheduleDrainTimer() {
  CheckValidSequence();
  if (drain_timer_.IsRunning()) {
    return;
  }
  const int64_t wait =
      buffer_->buffer_wait(TicksMicros(base::TimeTicks::Now()));
  if (wait >= 0) {
    drain_timer_.Start(FROM_HERE, base::Microseconds(wait),
                       base::BindOnce(&BottleneckBuffer::OnDrainTimer,
                                      weak_factory_.GetWeakPtr()));
  }
}

void BottleneckBuffer::OnDrainTimer() {
  CheckValidSequence();
  const int64_t wait =
      buffer_->buffer_wait(TicksMicros(base::TimeTicks::Now()));
  if (wait == 0) {
    PostDataReady();
  } else if (wait > 0) {
    ScheduleDrainTimer();
  }
}

void BottleneckBuffer::PostDataReady() {
  base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE,
      base::BindOnce(&BottleneckBuffer::DispatchDataReady,
                     weak_factory_.GetWeakPtr(), buffer_->generation()));
}

void BottleneckBuffer::PostSpaceAvailable() {
  base::SequencedTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE,
      base::BindOnce(&BottleneckBuffer::DispatchSpaceAvailable,
                     weak_factory_.GetWeakPtr(), buffer_->generation()));
}

void BottleneckBuffer::DispatchDataReady(uint64_t generation) {
  CheckValidSequence();
  if (generation == buffer_->generation()) {
    data_ready_cb_.Run();
  }
}

void BottleneckBuffer::DispatchSpaceAvailable(uint64_t generation) {
  CheckValidSequence();
  if (generation == buffer_->generation()) {
    space_available_cb_.Run();
  }
}

}  // namespace net
