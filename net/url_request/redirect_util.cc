// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/url_request/redirect_util.h"

#include "base/check.h"
#include "base/containers/span_rust.h"
#include "base/memory/scoped_refptr.h"
#include "net/http/http_request_headers.h"
#include "net/http/http_response_headers.h"
#include "net/http/http_util.h"
#include "net/url_request/redirect_info.h"
#include "net/url_request/redirect_policy.rs.h"
#include "url/gurl.h"
#include "url/origin.h"

namespace net {

namespace {

rust::Slice<const uint8_t> Bytes(std::string_view value) {
  return base::SpanToRustSlice(base::as_byte_span(value));
}

}  // namespace

// static
void RedirectUtil::UpdateHttpRequest(
    const GURL& original_url,
    std::string_view original_method,
    const RedirectInfo& redirect_info,
    const std::optional<std::vector<std::string>>& removed_headers,
    const std::optional<net::HttpRequestHeaders>& modified_headers,
    HttpRequestHeaders* request_headers,
    bool* should_clear_upload) {
  DCHECK(request_headers);
  DCHECK(should_clear_upload);

  *should_clear_upload = false;

  if (removed_headers) {
    for (const std::string& key : removed_headers.value()) {
      request_headers->RemoveHeader(key);
    }
  }

  const auto body_headers = redirect_policy::request_body_headers_to_remove(
      Bytes(original_method), Bytes(redirect_info.new_method));
  for (const auto& header : body_headers) {
    request_headers->RemoveHeader(std::string_view(header.name));
  }
  if (!body_headers.empty()) {
    *should_clear_upload = true;
  }

  // Reset Origin only after removing request-body headers and before merging
  // caller modifications. Use Chromium's opaque-origin serialization.
  const std::string_view origin_header(redirect_policy::origin_header_to_reset(
      url::IsSameOriginWith(redirect_info.new_url, original_url)));
  if (!origin_header.empty() && request_headers->HasHeader(origin_header)) {
    request_headers->SetHeader(origin_header, url::Origin().Serialize());
  }

  if (modified_headers) {
    request_headers->MergeFrom(modified_headers.value());
  }
}

// static
std::optional<std::string> RedirectUtil::GetReferrerPolicyHeader(
    const HttpResponseHeaders* response_headers) {
  if (!response_headers) {
    return std::nullopt;
  }
  return response_headers->GetNormalizedHeader("Referrer-Policy");
}

// static
scoped_refptr<HttpResponseHeaders> RedirectUtil::SynthesizeRedirectHeaders(
    const GURL& redirect_destination,
    ResponseCode response_code,
    const std::string& redirect_reason,
    const HttpRequestHeaders& request_headers) {
  const std::string& location = redirect_destination.spec();
  const std::optional<std::string> http_origin =
      request_headers.GetHeader(HttpRequestHeaders::kOrigin);
  const auto raw_fields = redirect_policy::synthesize_redirect_headers(
      static_cast<int>(response_code), Bytes(location), Bytes(redirect_reason),
      http_origin.has_value(),
      Bytes(http_origin ? std::string_view(*http_origin) : std::string_view()));
  auto fake_headers =
      base::MakeRefCounted<HttpResponseHeaders>(HttpUtil::AssembleRawHeaders(
          std::string(raw_fields.begin(), raw_fields.end())));
  DCHECK(fake_headers->IsRedirect(nullptr));

  return fake_headers;
}

}  // namespace net
