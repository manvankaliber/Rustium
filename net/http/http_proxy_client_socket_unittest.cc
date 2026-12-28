// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_proxy_client_socket.h"

#include "build/build_config.h"
#include "net/base/address_list.h"
#include "net/base/host_port_pair.h"
#include "net/base/proxy_chain.h"
#include "net/http/http_request_headers.h"
#include "net/http/http_response_headers.h"
#include "net/http/http_response_info.h"
#include "net/http/proxy_client_socket.h"
#include "net/socket/next_proto.h"
#include "net/socket/socket_tag.h"
#include "net/socket/socket_test_util.h"
#include "net/traffic_annotation/network_traffic_annotation_test_helper.h"
#include "testing/gtest/include/gtest/gtest.h"

namespace net {

namespace {

class ProxyResponseForTest : public ProxyClientSocket {
 public:
  using ProxyClientSocket::BuildTunnelRequest;
  using ProxyClientSocket::SanitizeProxyAuth;
};

TEST(HttpProxyClientSocketTest, TunnelRequestPreservesOverrides) {
  HttpRequestHeaders overrides;
  overrides.SetHeader("Host", "override.example:9");
  overrides.SetHeader("Proxy-Connection", "close");
  overrides.SetHeader("User-Agent", "override-agent");
  overrides.SetHeader("Proxy-Authorization", "Basic dXNlcjpwYXNz");
  HttpRequestHeaders headers;
  std::string line;
  ProxyResponseForTest::BuildTunnelRequest(HostPortPair("2001:db8::1", 443),
                                           overrides, "default-agent", &line,
                                           &headers);
  EXPECT_EQ("CONNECT [2001:db8::1]:443 HTTP/1.1\r\n", line);
  EXPECT_EQ("override.example:9", headers.GetHeader("Host"));
  EXPECT_EQ("close", headers.GetHeader("Proxy-Connection"));
  EXPECT_EQ("override-agent", headers.GetHeader("User-Agent"));
  EXPECT_EQ("Basic dXNlcjpwYXNz", headers.GetHeader("Proxy-Authorization"));
}

TEST(HttpProxyClientSocketTest, ChallengePreservesFramingAndBothAuthFields) {
  HttpResponseInfo response;
  response.headers = HttpResponseHeaders::TryToCreate(
      "HTTP/1.1 407 Proxy Authentication Required\r\n"
      "Proxy-Authenticate: Basic realm=\"first\"\r\n"
      "Set-Cookie: a=b\r\n"
      "pRoXy-AuThEnTiCaTe: Basic realm=\"second\"\r\n"
      "Connection: keep-alive\r\n"
      "Content-Length: 0\r\n"
      "SET-COOKIE: c=d\r\n"
      "WWW-Authenticate: Basic realm=\"origin\"\r\n\r\n");
  ASSERT_TRUE(response.headers);

  ProxyResponseForTest::SanitizeProxyAuth(response);

  EXPECT_EQ(407, response.headers->response_code());
  EXPECT_TRUE(response.headers->HasHeader("connection"));
  EXPECT_TRUE(response.headers->HasHeader("content-length"));
  EXPECT_FALSE(response.headers->HasHeader("set-cookie"));
  EXPECT_FALSE(response.headers->HasHeader("www-authenticate"));
  size_t cursor = 0;
  EXPECT_EQ("Basic realm=\"first\"",
            response.headers->EnumerateHeader(&cursor, "proxy-authenticate"));
  EXPECT_EQ("Basic realm=\"second\"",
            response.headers->EnumerateHeader(&cursor, "proxy-authenticate"));
  EXPECT_FALSE(
      response.headers->EnumerateHeader(&cursor, "proxy-authenticate"));
}

TEST(HttpProxyClientSocketTest, Tag) {
  StaticSocketDataProvider data;
  auto tagging_sock = std::make_unique<MockTaggingStreamSocket>(
      std::make_unique<MockTCPClientSocket>(AddressList(),
                                            nullptr /* net_log */, &data));
  auto* tagging_sock_ptr = tagging_sock.get();

  // |socket| takes ownership of |tagging_sock|, but the test keeps a non-owning
  // pointer to it.
  HttpProxyClientSocket socket(
      std::move(tagging_sock), /*user_agent=*/"", HostPortPair(), ProxyChain(),
      /*proxy_chain_index=*/0,
      /*http_auth_controller=*/nullptr,
      /*proxy_delegate=*/nullptr, TRAFFIC_ANNOTATION_FOR_TESTS);

  EXPECT_EQ(tagging_sock_ptr->tag(), SocketTag());
}

}  // namespace

}  // namespace net
