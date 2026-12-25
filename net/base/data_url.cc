// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// NOTE: based loosely on mozilla's nsDataChannel.cpp

#include "net/base/data_url.h"

#include <cstdint>
#include <string>
#include <string_view>

#include "base/base64.h"
#include "base/check.h"
#include "base/command_line.h"
#include "base/compiler_specific.h"
#include "base/containers/span_rust.h"
#include "base/feature_list.h"
#include "base/strings/escape.h"
#include "net/base/base64.h"
#include "net/base/data_url_parser.rs.h"
#include "net/base/features.h"
#include "net/http/http_response_headers.h"
#include "url/gurl.h"

namespace net {

namespace {

rust::Slice<const uint8_t> Bytes(std::string_view input) {
  return base::SpanToRustSlice(base::as_byte_span(input));
}

std::string_view StringView(const rust::Vec<uint8_t>& bytes) {
  if (bytes.empty()) {
    return {};
  }
  // SAFETY: The Rust vector holds `size()` initialized bytes and outlives the
  // returned view. Empty vectors can have a fabricated data pointer.
  return UNSAFE_BUFFERS(std::string_view(
      reinterpret_cast<const char*>(bytes.data()), bytes.size()));
}

bool HasRemoveWhitespaceCommandLineFlag() {
  const base::CommandLine* command_line =
      base::CommandLine::ForCurrentProcess();
  return command_line && command_line->HasSwitch(kRemoveWhitespaceForDataURLs);
}

bool DecodeBody(std::string_view raw_body,
                const data_url_parser::Metadata& metadata,
                std::string* data) {
  if (metadata.base64_encoded) {
    const auto decode =
        base::FeatureList::IsEnabled(features::kSimdutfBase64Support)
            ? &SimdutfBase64Decode
            : static_cast<decltype(&SimdutfBase64Decode)>(&base::Base64Decode);
    // Keep the feature cached on the first base64 payload decode.
    static const bool further_optimize =
        base::FeatureList::IsEnabled(features::kFurtherOptimizeParsingDataUrls);
    using Policy = base::Base64DecodePolicy;
    // Try the original body first to skip percent-decoding on the fast path.
    return decode(raw_body, data,
                  further_optimize ? Policy::kForgiving : Policy::kStrict) ||
           decode(base::UnescapeBinaryURLComponent(raw_body), data,
                  Policy::kForgiving);
  }

  if (HasRemoveWhitespaceCommandLineFlag()) {
    const auto stripped = data_url_parser::strip_body_whitespace(
        Bytes(StringView(metadata.mime_type)), Bytes(raw_body));
    if (stripped.changed) {
      *data = base::UnescapeBinaryURLComponent(StringView(stripped.bytes));
      return true;
    }
  }
  *data = base::UnescapeBinaryURLComponent(raw_body);
  return true;
}

}  // namespace

bool DataURL::Parse(const GURL& url,
                    std::string* mime_type,
                    std::string* charset,
                    std::string* data) {
  if (!url.is_valid() || !url.has_scheme()) {
    return false;
  }

  DCHECK(mime_type->empty());
  DCHECK(charset->empty());
  DCHECK(!data || data->empty());

  const std::string_view content = url.GetContentPiece();
  const size_t comma = content.find(',');
  if (comma == std::string_view::npos) {
    return false;
  }

  const auto metadata = data_url_parser::parse_metadata(
      Bytes(content.substr(0, comma)),
      base::FeatureList::IsEnabled(
          features::kDataUrlMimeTypeParameterPreservation));
  if (!metadata.valid ||
      (data && !DecodeBody(content.substr(comma + 1), metadata, data))) {
    return false;
  }

  *mime_type = StringView(metadata.mime_type);
  *charset = StringView(metadata.charset);
  return true;
}

Error DataURL::BuildResponse(const GURL& url,
                             std::string_view method,
                             std::string* mime_type,
                             std::string* charset,
                             std::string* data,
                             scoped_refptr<HttpResponseHeaders>* headers) {
  DCHECK(data);
  DCHECK(!*headers);

  std::string parsed_mime_type;
  if (!Parse(url, &parsed_mime_type, charset, data)) {
    return ERR_INVALID_URL;
  }

  DCHECK(!parsed_mime_type.empty());
  const auto response = data_url_parser::prepare_response(
      Bytes(parsed_mime_type), Bytes(*charset), Bytes(method));
  *headers = HttpResponseHeaders::TryToCreateForDataURL(
      StringView(response.content_type));
  DCHECK(*headers);

  if (response.mime_type_length == 0) {
    return ERR_INVALID_URL;
  }
  mime_type->assign(parsed_mime_type, response.mime_type_start,
                    response.mime_type_length);
  if (response.clear_body) {
    data->clear();
  }
  return OK;
}

}  // namespace net
