// Copyright 2011 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_auth_handler_digest.h"

#include <array>
#include <string>
#include <string_view>

#include "base/logging.h"
#include "base/memory/ptr_util.h"
#include "base/notreached.h"
#include "base/strings/string_number_conversions.h"
#include "base/strings/utf_string_conversions.h"
#include "crypto/random.h"
#include "net/base/net_errors.h"
#include "net/base/url_util.h"
#include "net/dns/host_resolver.h"
#include "net/http/http_auth.h"
#include "net/http/http_auth_challenge_tokenizer.h"
#include "net/http/http_auth_rust_adapter.h"
#include "net/http/http_request_info.h"
#include "url/gurl.h"

namespace net {

using http_auth_params::Bytes;

HttpAuthHandlerDigest::NonceGenerator::NonceGenerator() = default;

HttpAuthHandlerDigest::NonceGenerator::~NonceGenerator() = default;

HttpAuthHandlerDigest::DynamicNonceGenerator::DynamicNonceGenerator() = default;

std::string HttpAuthHandlerDigest::DynamicNonceGenerator::GenerateNonce()
    const {
  // This is how mozilla generates their cnonce -- a 16 digit hex string.

  std::array<uint8_t, 8> rand_bytes;
  crypto::RandBytes(rand_bytes);

  std::string cnonce;
  cnonce.reserve(16);
  for (const uint8_t byte : rand_bytes) {
    // It shouldn't matter whether this is capitalized or not, but safest to
    // preserve behavior of using lowercase hex strings.
    base::AppendHexEncodedByte(byte, cnonce, /*uppercase=*/false);
  }
  DCHECK_EQ(cnonce.size(), 16u);
  return cnonce;
}

HttpAuthHandlerDigest::FixedNonceGenerator::FixedNonceGenerator(
    const std::string& nonce)
    : nonce_(nonce) {}

std::string HttpAuthHandlerDigest::FixedNonceGenerator::GenerateNonce() const {
  return nonce_;
}

HttpAuthHandlerDigest::Factory::Factory()
    : nonce_generator_(std::make_unique<DynamicNonceGenerator>()) {}

HttpAuthHandlerDigest::Factory::~Factory() = default;

void HttpAuthHandlerDigest::Factory::set_nonce_generator(
    std::unique_ptr<const NonceGenerator> nonce_generator) {
  nonce_generator_ = std::move(nonce_generator);
}

int HttpAuthHandlerDigest::Factory::CreateAuthHandler(
    HttpAuthChallengeTokenizer* challenge,
    HttpAuth::Target target,
    const SSLInfo& ssl_info,
    const NetworkAnonymizationKey& network_anonymization_key,
    const url::SchemeHostPort& scheme_host_port,
    CreateReason reason,
    int digest_nonce_count,
    const NetLogWithSource& net_log,
    HostResolver* host_resolver,
    std::unique_ptr<HttpAuthHandler>* handler) {
  // TODO(cbentzel): Move towards model of parsing in the factory
  //                 method and only constructing when valid.
  auto tmp_handler = base::WrapUnique(
      new HttpAuthHandlerDigest(digest_nonce_count, nonce_generator_.get()));
  if (!tmp_handler->InitFromChallenge(challenge, target, ssl_info,
                                      network_anonymization_key,
                                      scheme_host_port, net_log)) {
    return ERR_INVALID_RESPONSE;
  }
  *handler = std::move(tmp_handler);
  return OK;
}

bool HttpAuthHandlerDigest::Init(
    HttpAuthChallengeTokenizer* challenge,
    const SSLInfo& ssl_info,
    const NetworkAnonymizationKey& network_anonymization_key) {
  return ParseChallenge(challenge);
}

int HttpAuthHandlerDigest::GenerateAuthTokenImpl(
    const AuthCredentials* credentials,
    const HttpRequestInfo* request,
    CompletionOnceCallback callback,
    std::string* auth_token) {
  // Generate a random client nonce.
  std::string cnonce = nonce_generator_->GenerateNonce();

  // Extract the request method and path -- the meaning of 'path' is overloaded
  // in certain cases, to be a hostname.
  std::string method;
  std::string path;
  GetRequestMethodAndPath(request, &method, &path);

  *auth_token =
      AssembleCredentials(method, path, *credentials, cnonce, nonce_count_);
  return OK;
}

HttpAuth::AuthorizationResult HttpAuthHandlerDigest::HandleAnotherChallengeImpl(
    HttpAuthChallengeTokenizer* challenge) {
  using Response = http_auth_params::ChallengeResponse;
  switch (http_auth_params::another_digest(Bytes(challenge->auth_scheme()),
                                           Bytes(challenge->params()),
                                           Bytes(original_realm_))) {
    case Response::Invalid:
      return HttpAuth::AUTHORIZATION_RESULT_INVALID;
    case Response::Stale:
      return HttpAuth::AUTHORIZATION_RESULT_STALE;
    case Response::DifferentRealm:
      return HttpAuth::AUTHORIZATION_RESULT_DIFFERENT_REALM;
    case Response::Reject:
      return HttpAuth::AUTHORIZATION_RESULT_REJECT;
  }
  NOTREACHED();
}

HttpAuthHandlerDigest::HttpAuthHandlerDigest(
    int nonce_count,
    const NonceGenerator* nonce_generator)
    : nonce_count_(nonce_count), nonce_generator_(nonce_generator) {
  DCHECK(nonce_generator_);
}

HttpAuthHandlerDigest::~HttpAuthHandlerDigest() = default;

bool HttpAuthHandlerDigest::ParseChallenge(
    HttpAuthChallengeTokenizer* challenge) {
  auth_scheme_ = HttpAuth::AUTH_SCHEME_DIGEST;
  score_ = 2;
  properties_ = ENCRYPTS_IDENTITY;
  using RustAlgorithm = http_auth_params::Algorithm;
  static_assert(static_cast<RustAlgorithm>(Algorithm::UNSPECIFIED) ==
                RustAlgorithm::Unspecified);
  static_assert(static_cast<RustAlgorithm>(Algorithm::MD5) ==
                RustAlgorithm::Md5);
  static_assert(static_cast<RustAlgorithm>(Algorithm::MD5_SESS) ==
                RustAlgorithm::Md5Sess);
  static_assert(static_cast<RustAlgorithm>(Algorithm::SHA256) ==
                RustAlgorithm::Sha256);
  static_assert(static_cast<RustAlgorithm>(Algorithm::SHA256_SESS) ==
                RustAlgorithm::Sha256Sess);

  const auto parsed = http_auth_params::parse_digest(
      Bytes(challenge->auth_scheme()), Bytes(challenge->params()), userhash_);
  for (size_t i = 0; i < parsed.skipped_properties; ++i) {
    DVLOG(1) << "Skipping unrecognized digest property";
  }
  if (parsed.unsupported_algorithm) {
    DVLOG(1) << "Unknown value of algorithm";
  }
  stale_ = parsed.stale;
  algorithm_ = static_cast<Algorithm>(parsed.algorithm);
  qop_ = parsed.auth ? QOP_AUTH : QOP_UNSPECIFIED;
  userhash_ = parsed.userhash;
  nonce_ = http_auth_params::CopyBytes(parsed.nonce);
  domain_ = http_auth_params::CopyBytes(parsed.domain);
  opaque_ = http_auth_params::CopyBytes(parsed.opaque);
  return http_auth_params::NormalizeRealms(parsed.realms, &realm_,
                                           &original_realm_) &&
         parsed.valid;
}

void HttpAuthHandlerDigest::GetRequestMethodAndPath(
    const HttpRequestInfo* request,
    std::string* method,
    std::string* path) const {
  DCHECK(request);

  const GURL& url = request->url;

  if (http_auth_params::digest_uses_connect(target_ == HttpAuth::AUTH_PROXY,
                                            Bytes(url.scheme()))) {
    *method = "CONNECT";
    *path = GetHostAndPort(url);
  } else {
    *method = request->method;
    *path = url.PathForRequest();
  }
}

std::string HttpAuthHandlerDigest::AssembleCredentials(
    const std::string& method,
    const std::string& path,
    const AuthCredentials& credentials,
    const std::string& cnonce,
    int nonce_count) const {
  const std::string username = base::UTF16ToUTF8(credentials.username());
  const std::string password = base::UTF16ToUTF8(credentials.password());
  const http_auth_params::DigestRequest request{
      .algorithm = static_cast<http_auth_params::Algorithm>(algorithm_),
      .auth = qop_ == QOP_AUTH,
      .userhash = userhash_,
      .nonce_count = nonce_count,
      .username = Bytes(username),
      .password = Bytes(password),
      .realm = Bytes(realm_),
      .original_realm = Bytes(original_realm_),
      .nonce = Bytes(nonce_),
      .opaque = Bytes(opaque_),
      .method = Bytes(method),
      .path = Bytes(path),
      .cnonce = Bytes(cnonce),
  };
  return http_auth_params::CopyBytes(
      http_auth_params::digest_credentials(request));
}

}  // namespace net
