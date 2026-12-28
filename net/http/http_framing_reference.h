// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Frozen wire helpers from net/http/http_util.cc at
// 4ccc42402a169f48a1d61c1da4eb3086d193ecb8. Test targets only.

#ifndef NET_HTTP_HTTP_FRAMING_REFERENCE_H_
#define NET_HTTP_HTTP_FRAMING_REFERENCE_H_

#include <cstddef>
#include <cstdint>
#include <set>
#include <string>
#include <string_view>

#include "base/containers/span.h"

namespace net::http_framing_reference {

size_t LocateStartOfStatusLine(base::span<const uint8_t> buf);
size_t LocateEndOfHeaders(base::span<const uint8_t> buf, size_t i);
size_t LocateEndOfAdditionalHeaders(base::span<const uint8_t> buf, size_t i);
std::string AssembleRawHeaders(std::string_view input);
std::string ConvertHeadersBackToHTTPResponse(const std::string& str);
bool ParseAcceptEncoding(const std::string& input, std::set<std::string>* out);
bool ParseContentEncoding(const std::string& input, std::set<std::string>* out);

}  // namespace net::http_framing_reference

#endif  // NET_HTTP_HTTP_FRAMING_REFERENCE_H_
