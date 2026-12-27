// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_HTTP_HTTP_AUTH_RUST_ADAPTER_H_
#define NET_HTTP_HTTP_AUTH_RUST_ADAPTER_H_

#include <string>
#include <string_view>
#include <utility>

#include "base/containers/span_rust.h"
#include "net/base/net_string_util.h"
#include "net/http/http_auth_params.rs.h"

namespace net::http_auth_params {

inline rust::Slice<const uint8_t> Bytes(std::string_view input) {
  return base::SpanToRustSlice(base::as_byte_span(input));
}

inline std::string CopyBytes(const rust::Vec<uint8_t>& bytes) {
  return bytes.empty() ? std::string()
                       : std::string(bytes.begin(), bytes.end());
}

// The final occurrence wins, but an earlier conversion error still fails
// the challenge. Retain the wire spelling separately for Digest.
inline bool NormalizeRealms(const rust::Vec<Realm>& realms,
                            std::string* normalized,
                            std::string* original = nullptr) {
  normalized->clear();
  if (original) {
    original->clear();
  }
  for (const auto& realm : realms) {
    std::string wire = CopyBytes(realm.bytes);
    if (!ConvertToUtf8AndNormalize(wire, kCharsetLatin1, normalized)) {
      return false;
    }
    if (original) {
      *original = std::move(wire);
    }
  }
  return true;
}

}  // namespace net::http_auth_params

#endif  // NET_HTTP_HTTP_AUTH_RUST_ADAPTER_H_
