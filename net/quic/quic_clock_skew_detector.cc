// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/quic/quic_clock_skew_detector.h"

#include "net/quic/quic_session_connectivity.rs.h"

namespace net {

QuicClockSkewDetector::QuicClockSkewDetector(base::TimeTicks ticks_time,
                                             base::Time wall_time)
    : state_(quic_session_connectivity::new_clock_skew(
          ticks_time.since_origin().InMicroseconds(),
          wall_time.ToDeltaSinceWindowsEpoch().InMicroseconds())) {}

QuicClockSkewDetector::QuicClockSkewDetector(const QuicClockSkewDetector& other)
    : state_(other.state_->clone_clock()) {}

QuicClockSkewDetector& QuicClockSkewDetector::operator=(
    const QuicClockSkewDetector& other) {
  state_ = other.state_->clone_clock();
  return *this;
}

QuicClockSkewDetector::~QuicClockSkewDetector() = default;

bool QuicClockSkewDetector::ClockSkewDetected(base::TimeTicks ticks_now,
                                              base::Time wall_now) {
  return state_->observe(ticks_now.since_origin().InMicroseconds(),
                         wall_now.ToDeltaSinceWindowsEpoch().InMicroseconds());
}

}  // namespace net
