// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_framing_reference.h"

#include <set>
#include <string>
#include <string_view>

#include "base/strings/strcat.h"
#include "net/http/http_util.h"
#include "testing/gtest/include/gtest/gtest.h"

namespace net {
namespace {

TEST(HttpUtilTest, WireBoundariesMatchOriginalAtEveryResumeOffset) {
  // Include non-ASCII bytes, embedded nulls and an empty view in a status
  // prefix. The status search accepts at most four leading bytes of slop.
  for (size_t slop = 0; slop <= 6; ++slop) {
    for (std::string_view status :
         {"", "ht", "htT", "hTTp", "HTTP/1.1 200 OK"}) {
      for (std::string_view line_break :
           {"\n", "\r", "\r\n", "\n\r", "\n\r\r", "\r\r\n", "\n\r\n"}) {
        for (std::string_view tail :
             {"", "\n", "\r\n", "\r", "x\n", "\r\nbody"}) {
          std::string input(slop, '\xff');
          if (slop) {
            input.front() = '\0';
          }
          base::StrAppend(&input, {status, line_break, tail});
          const auto bytes = base::as_byte_span(input);
          ASSERT_EQ(HttpUtil::LocateStartOfStatusLine(bytes),
                    http_framing_reference::LocateStartOfStatusLine(bytes))
              << input;
          for (size_t i = 0; i <= bytes.size() + 1; ++i) {
            ASSERT_EQ(HttpUtil::LocateEndOfHeaders(bytes, i),
                      http_framing_reference::LocateEndOfHeaders(bytes, i))
                << input << " at " << i;
            ASSERT_EQ(
                HttpUtil::LocateEndOfAdditionalHeaders(bytes, i),
                http_framing_reference::LocateEndOfAdditionalHeaders(bytes, i))
                << input << " at " << i;
          }
        }
      }
    }
  }
}

TEST(HttpUtilTest, WireFoldingAndEmbeddedBytesMatchOriginal) {
  for (std::string_view first :
       {"", ":", " no: value", "invalid", "X:", "X: one", "Y :\t"}) {
    for (std::string_view continuation :
         {"", "\t", " ", " more", "\tZ: value", "Z:"}) {
      for (int c = 0; c <= 255; ++c) {
        const std::string octet(1, static_cast<char>(c));
        const auto input =
            base::StrCat({"junkHtTP/1.0 200 OK\r\n", first, octet, "\n",
                          continuation, octet, "\r\n next\n\n"});
        const auto expected = http_framing_reference::AssembleRawHeaders(input);
        ASSERT_EQ(HttpUtil::AssembleRawHeaders(input), expected) << input;
        ASSERT_EQ(
            HttpUtil::ConvertHeadersBackToHTTPResponse(expected),
            http_framing_reference::ConvertHeadersBackToHTTPResponse(expected))
            << input;
      }
    }
  }
}

TEST(HttpUtilTest, EncodingResultsAndOutputOnErrorMatchOriginal) {
  for (std::string_view coding : {"", " ", "x-gZip", "compress", "X-Compress",
                                  "zSTd", "*", "gzip,identity", "d e", "x\""}) {
    for (std::string_view separator :
         {"", ",", " ;q=", ";\tQ = ", ";x=", ";q==", ";;", " ", ";"}) {
      for (std::string_view q :
           {"", "0", "1", ".", "0.", "1.", "0.0", "0.001", "1.000", "1.01",
            "0.0000", "0.a", "1\n", "0,br", "\"1\""}) {
        const auto input = base::StrCat({"deflate,", coding, separator, q});
        std::set<std::string> expected = {"sentinel"};
        auto actual = expected;
        ASSERT_EQ(HttpUtil::ParseAcceptEncoding(input, &actual),
                  http_framing_reference::ParseAcceptEncoding(input, &expected))
            << input;
        ASSERT_EQ(actual, expected) << input;
        expected = actual = {"sentinel"};
        ASSERT_EQ(
            HttpUtil::ParseContentEncoding(input, &actual),
            http_framing_reference::ParseContentEncoding(input, &expected))
            << input;
        ASSERT_EQ(actual, expected) << input;
      }
    }
  }
}

}  // namespace
}  // namespace net
