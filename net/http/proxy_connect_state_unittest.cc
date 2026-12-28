// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/base/net_errors.h"
#include "net/http/proxy_connect_state.rs.h"
#include "testing/gtest/include/gtest/gtest.h"

namespace net {
namespace {
using proxy_connect_state::Completion;
using proxy_connect_state::Next;

TEST(ProxyConnectStateTest, Http2WaitsForHeadersWhileQuicReadsThem) {
  for (int result : {0, 7}) {
    auto h2 = proxy_connect_state::complete(Completion::Send, result, false,
                                            false, ERR_IO_PENDING,
                                            ERR_TUNNEL_CONNECTION_FAILED);
    EXPECT_EQ(Next::WaitReply, h2.next);
    EXPECT_EQ(ERR_IO_PENDING, h2.result);
    EXPECT_TRUE(h2.begin_read_log);
    auto h3 = proxy_connect_state::complete(Completion::Send, result, true,
                                            false, ERR_IO_PENDING,
                                            ERR_TUNNEL_CONNECTION_FAILED);
    EXPECT_EQ(Next::ReadReply, h3.next);
    EXPECT_EQ(OK, h3.result);
    EXPECT_TRUE(h3.begin_read_log);
  }
}

TEST(ProxyConnectStateTest, DelegateFailureAndOldVersionStopHandshake) {
  for (bool quic : {false, true}) {
    auto failure = proxy_connect_state::complete(
        Completion::ResponseHeaders, ERR_ACCESS_DENIED, quic, true,
        ERR_IO_PENDING, ERR_TUNNEL_CONNECTION_FAILED);
    EXPECT_EQ(Next::None, failure.next);
    EXPECT_EQ(ERR_ACCESS_DENIED, failure.result);
    EXPECT_FALSE(failure.log_response);
    auto old_version = proxy_connect_state::complete(
        Completion::Read, OK, quic, false, ERR_IO_PENDING,
        ERR_TUNNEL_CONNECTION_FAILED);
    EXPECT_EQ(Next::None, old_version.next);
    EXPECT_EQ(ERR_TUNNEL_CONNECTION_FAILED, old_version.result);
    EXPECT_FALSE(old_version.log_response);
  }
}
}  // namespace
}  // namespace net
