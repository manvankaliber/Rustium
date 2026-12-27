// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#ifndef NET_HTTP_HTTP_AUTH_DIGEST_PROVIDER_H_
#define NET_HTTP_HTTP_AUTH_DIGEST_PROVIDER_H_

#include <array>
#include <cstdint>

#include "third_party/boringssl/src/include/openssl/digest.h"
#include "third_party/rust/cxx/v1/cxx.h"

namespace net::http_auth_params {

// Synchronous BoringSSL provider. The optional second slice lets callers
// supply a password directly without retaining it in a concatenated buffer.
inline uint32_t digest_raw(bool sha256,
                           rust::Slice<const uint8_t> bytes,
                           rust::Slice<const uint8_t> tail,
                           std::array<uint8_t, EVP_MAX_MD_SIZE>& digest) {
  bssl::ScopedEVP_MD_CTX ctx;
  if (!EVP_DigestInit(ctx.get(), sha256 ? EVP_sha256() : EVP_md5()) ||
      !EVP_DigestUpdate(ctx.get(), bytes.data(), bytes.size()) ||
      (!tail.empty() &&
       !EVP_DigestUpdate(ctx.get(), tail.data(), tail.size()))) {
    return 0;
  }
  unsigned int length = 0;
  return EVP_DigestFinal_ex(ctx.get(), digest.data(), &length) ? length : 0;
}

}  // namespace net::http_auth_params

#endif  // NET_HTTP_HTTP_AUTH_DIGEST_PROVIDER_H_
