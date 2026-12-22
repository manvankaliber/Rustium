// Copyright 2023 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_connection_info.h"

#include "base/notreached.h"
#include "net/http/http_framing.rs.h"

namespace net {

// New persisted values require corresponding protocol labels and groups.
static_assert(static_cast<int>(HttpConnectionInfo::kMaxValue) == 42);
static_assert(static_cast<int>(HttpConnectionInfoCoarse::kHTTP1) == 0);
static_assert(static_cast<int>(HttpConnectionInfoCoarse::kHTTP2) == 1);
static_assert(static_cast<int>(HttpConnectionInfoCoarse::kQUIC) == 2);
static_assert(static_cast<int>(HttpConnectionInfoCoarse::kOTHER) == 3);
static_assert(static_cast<int>(HttpConnectionInfoCoarse::kMaxValue) == 3);

std::string_view HttpConnectionInfoToString(HttpConnectionInfo info) {
  const std::string_view label(
      http_framing::protocol_label(static_cast<int>(info)));
  if (label.empty()) {
    NOTREACHED();
  }
  return label;
}

// Returns a more coarse-grained description of the protocol used to fetch the
// response.
//
// This is used for histograms, so the returned value must not change.
// LINT.IfChange(HttpConnectionInfoCoarseToString)
std::string_view HttpConnectionInfoCoarseToString(
    HttpConnectionInfoCoarse connection_info_coarse) {
  switch (connection_info_coarse) {
    case HttpConnectionInfoCoarse::kHTTP1:
      return "Http1";
    case HttpConnectionInfoCoarse::kHTTP2:
      return "Http2";
    case HttpConnectionInfoCoarse::kQUIC:
      return "Http3";
    case HttpConnectionInfoCoarse::kOTHER:
      return "Other";
  }
}
// LINT.ThenChange(//tools/metrics/histograms/metadata/page/histograms.xml:ConnectionProtocolType)

HttpConnectionInfoCoarse HttpConnectionInfoToCoarse(HttpConnectionInfo info) {
  const int group = http_framing::protocol_group(static_cast<int>(info));
  if (group < 0) {
    NOTREACHED();
  }
  return static_cast<HttpConnectionInfoCoarse>(group);
}

}  // namespace net
