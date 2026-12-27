// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// The rules for parsing content-types were borrowed from Firefox:
// http://lxr.mozilla.org/mozilla/source/netwerk/base/src/nsURLHelper.cpp#834

#include "net/http/http_util.h"

#include <array>
#include <optional>
#include <string>
#include <string_view>
#include <utility>

#include "base/check.h"
#include "base/containers/span_rust.h"
#include "base/time/time.h"
#include "net/base/mime_type_rust_adapter.h"
#include "net/base/mime_util.h"
#include "net/base/parse_number.h"
#include "net/base/url_util.h"
#include "net/http/http_fields.rs.h"
#include "net/http/http_framing.rs.h"
#include "net/http/http_preferences.rs.h"
#include "net/http/http_range_ffi.h"
#include "net/http/http_response_headers.h"
#include "url/gurl.h"

namespace net {
namespace {

rust::Slice<const uint8_t> Bytes(std::string_view input) {
  return base::SpanToRustSlice(base::as_byte_span(input));
}

std::string CopyBytes(const rust::Vec<uint8_t>& bytes) {
  return bytes.empty() ? std::string()
                       : std::string(bytes.begin(), bytes.end());
}

std::string_view View(std::string_view input, http_fields::Bounds bounds) {
  return input.substr(bounds.begin, bounds.end - bounds.begin);
}

bool ParseCodings(std::string_view input,
                  bool accept,
                  std::set<std::string>* result) {
  DCHECK(result);
  auto parsed = http_fields::parse_codings(Bytes(input), accept);
  if (parsed.replace) {
    result->clear();
    for (const auto& coding : parsed.entries) {
      result->insert(CopyBytes(coding.bytes));
    }
  }
  return parsed.valid;
}

bool HasValidator(HttpVersion version,
                  std::optional<std::string_view> etag,
                  std::optional<std::string_view> modified,
                  std::optional<std::string_view> date,
                  bool strong) {
  const auto action =
      http_fields::validator(version.major_value(), version.minor_value(),
                             Bytes(etag.value_or("")), strong);
  switch (action) {
    case http_fields::Validator::None:
      return false;
    case http_fields::Validator::Present:
      return true;
    case http_fields::Validator::CheckModified:
      break;
  }
  // Keep the platform's permissive date parser and saturated time arithmetic.
  base::Time last_modified;
  if (!modified ||
      !base::Time::FromString(std::string(*modified).c_str(), &last_modified)) {
    return false;
  }
  if (!strong) {
    return true;
  }
  base::Time response_date;
  return date &&
         base::Time::FromString(std::string(*date).c_str(), &response_date) &&
         http_fields::strong_date_validator(
             (response_date - last_modified).InMicroseconds());
}

}  // namespace

// HttpUtil -------------------------------------------------------------------

std::string HttpUtil::GenerateRequestLine(std::string_view method,
                                          const GURL& url,
                                          bool is_for_get_to_http_proxy) {
  const std::string path = is_for_get_to_http_proxy
                               ? HttpUtil::SpecForRequest(url)
                               : url.PathForRequest();
  return CopyBytes(http_fields::request_line(Bytes(method), Bytes(path)));
}

// static
std::string HttpUtil::SpecForRequest(const GURL& url) {
  DCHECK(url.is_valid() &&
         (url.SchemeIsHTTPOrHTTPS() || url.SchemeIsWSOrWSS()));
  return SimplifyUrlForRequest(url).spec();
}

// static
void HttpUtil::ParseContentType(std::string_view content_type_str,
                                std::string* mime_type,
                                std::string* charset,
                                bool* had_charset,
                                std::string* boundary) {
  const mime_type_internal::ContentTypeState state(mime_type, had_charset);
  const auto plan = mime_type_internal::parse_content_type(
      mime_type_internal::Bytes(content_type_str), state, boundary != nullptr,
      boundary == mime_type);
  // Rust decides grammar, normalization, state reads and which writes occur.
  // Stage every selected value before any caller mutation can invalidate input.
  std::string mime_value;
  std::string charset_value;
  std::string boundary_value;
  if (plan.write_mime) {
    mime_value =
        mime_type_internal::View(content_type_str, plan.scratch, plan.mime);
  }
  if (plan.write_charset) {
    charset_value =
        mime_type_internal::View(content_type_str, plan.scratch, plan.charset);
  }
  if (plan.write_boundary) {
    boundary_value =
        mime_type_internal::View(content_type_str, plan.scratch, plan.boundary);
  }
  // Preserve boundary-before-MIME-before-charset order for output aliases.
  if (plan.write_boundary) {
    *boundary = std::move(boundary_value);
  }
  if (plan.write_mime) {
    *mime_type = std::move(mime_value);
  }
  if (plan.write_charset) {
    *had_charset = true;
    *charset = std::move(charset_value);
  }
}

// static
bool HttpUtil::ParseRangeHeader(std::string_view ranges_specifier,
                                std::vector<HttpByteRange>* ranges) {
  if (ranges_specifier.empty()) {
    return false;
  }
  http_range_internal::SmallRanges buffer;
  const uint8_t state = http_range_internal::rustium_http_range_list_small(
      reinterpret_cast<const uint8_t*>(ranges_specifier.data()),
      ranges_specifier.size(), &buffer);
  if (state & http_range_internal::kListHasEntries) {
    const http_range_internal::ScopedSmallRangeList owned(buffer);
    // Preserve valid prefixes even if a later entry is malformed.
    for (const auto& parsed : owned.values()) {
      HttpByteRange range;
      range.set_first_byte_position(parsed.first);
      range.set_last_byte_position(parsed.last);
      range.set_suffix_length(parsed.suffix);
      ranges->push_back(range);
    }
  }
  // Invalid input must not inspect caller storage when no prefix was appended.
  return (state & http_range_internal::kListSyntaxValid) && !ranges->empty();
}

// Parses Fetch's "single range header value" for the "bytes" range
// unit. Optional HTTP tab/space around '=' and '-' is accepted only when
// allow_whitespace is true. At least one side of the range must contain
// digits.
std::optional<HttpByteRange> HttpUtil::ParseFetchSingleRange(
    std::string_view range_header_value,
    bool allow_whitespace) {
  http_range_internal::ParsedRange parsed;
  if (!http_range_internal::rustium_http_range_fetch(
          reinterpret_cast<const uint8_t*>(range_header_value.data()),
          range_header_value.size(), allow_whitespace, &parsed)) {
    return std::nullopt;
  }
  HttpByteRange range;
  range.set_first_byte_position(parsed.first);
  range.set_last_byte_position(parsed.last);
  range.set_suffix_length(parsed.suffix);
  return range;
}

// static
// From RFC 2616 14.16:
// content-range-spec =
//     bytes-unit SP byte-range-resp-spec "/" ( instance-length | "*" )
// byte-range-resp-spec = (first-byte-pos "-" last-byte-pos) | "*"
// instance-length = 1*DIGIT
// bytes-unit = "bytes"
bool HttpUtil::ParseContentRangeHeaderFor206(
    std::string_view content_range_spec,
    int64_t* first_byte_position,
    int64_t* last_byte_position,
    int64_t* instance_length) {
  // The adapter initializes outputs before borrowing input and scopes each
  // input borrow between sequential scalar writes, preserving aliases.
  return http_range_internal::rustium_http_range_content(
      reinterpret_cast<const uint8_t*>(content_range_spec.data()),
      content_range_spec.size(), first_byte_position, last_byte_position,
      instance_length);
}

// static
bool HttpUtil::ParseRetryAfterHeader(const std::string& retry_after_string,
                                     base::Time now,
                                     base::TimeDelta* retry_after) {
  uint32_t seconds;
  base::Time time;
  base::TimeDelta interval;

  if (ParseUint32(retry_after_string, ParseIntFormat::NON_NEGATIVE, &seconds)) {
    interval = base::Seconds(seconds);
  } else if (base::Time::FromUTCString(retry_after_string.c_str(), &time)) {
    interval = time - now;
  } else {
    return false;
  }

  if (interval < base::Seconds(0)) {
    return false;
  }

  *retry_after = interval;
  return true;
}

// static
std::string HttpUtil::TimeFormatHTTP(base::Time time) {
  base::Time::Exploded fields;
  time.UTCExplode(&fields);
  return std::string(http_fields::http_date(
      fields.year, fields.month, fields.day_of_week, fields.day_of_month,
      fields.hour, fields.minute, fields.second));
}

bool HttpUtil::IsMethodSafe(std::string_view method) {
  return http_fields::safe_method(Bytes(method));
}

bool HttpUtil::IsMethodIdempotent(std::string_view method) {
  return http_fields::idempotent_method(Bytes(method));
}

bool HttpUtil::IsSafeHeader(std::string_view name, std::string_view value) {
  return http_fields::safe_header(Bytes(name), Bytes(value));
}

bool HttpUtil::IsValidHeaderName(std::string_view name) {
  return IsToken(name);
}

bool HttpUtil::IsValidHeaderValue(std::string_view value) {
  return http_fields::valid_value(Bytes(value));
}

bool HttpUtil::IsNonCoalescingHeader(std::string_view name) {
  return http_fields::non_coalescing(Bytes(name));
}

void HttpUtil::TrimLWS(std::string::const_iterator* begin,
                       std::string::const_iterator* end) {
  if (*begin >= *end) {
    return;
  }
  const std::string_view input(*begin, *end);
  const auto bounds = http_fields::trim(Bytes(input), 0, input.size());
  *end = *begin + bounds.end;
  *begin += bounds.begin;
}

std::string_view HttpUtil::TrimLWS(std::string_view input) {
  return View(input, http_fields::trim(Bytes(input), 0, input.size()));
}

void HttpUtil::TrimLWS(std::string_view input, size_t& begin, size_t& end) {
  if (begin >= end) {
    return;
  }
  // Builders may still be initializing other bytes in the backing allocation.
  const auto initialized = input.substr(begin, end - begin);
  const auto bounds =
      http_fields::trim(Bytes(initialized), 0, initialized.size());
  end = begin + bounds.end;
  begin += bounds.begin;
}

bool HttpUtil::IsTokenChar(char c) {
  return http_fields::token_byte(static_cast<uint8_t>(c));
}

bool HttpUtil::IsToken(std::string_view input) {
  return http_fields::is_token(Bytes(input));
}

bool HttpUtil::IsParmName(std::string_view input) {
  return http_fields::is_parm_name(Bytes(input));
}

std::string HttpUtil::Unquote(std::string_view input) {
  const auto decoded = http_fields::unquote(Bytes(input), false);
  return decoded.valid ? CopyBytes(decoded.bytes) : std::string(input);
}

bool HttpUtil::StrictUnquote(std::string_view input, std::string* out) {
  const auto decoded = http_fields::unquote(Bytes(input), true);
  if (decoded.valid) {
    *out = CopyBytes(decoded.bytes);
  }
  return decoded.valid;
}

std::string HttpUtil::Quote(std::string_view input) {
  return CopyBytes(http_fields::quote(Bytes(input)));
}

size_t HttpUtil::LocateStartOfStatusLine(base::span<const uint8_t> buf) {
  return http_framing::status_start(base::SpanToRustSlice(buf));
}

size_t HttpUtil::LocateEndOfAdditionalHeaders(base::span<const uint8_t> buf,
                                              size_t i) {
  return http_framing::find_header_end(base::SpanToRustSlice(buf), i, true);
}

size_t HttpUtil::LocateEndOfHeaders(base::span<const uint8_t> buf, size_t i) {
  return http_framing::find_header_end(base::SpanToRustSlice(buf), i, false);
}

std::string HttpUtil::AssembleRawHeaders(std::string_view input) {
  return CopyBytes(http_fields::assemble(Bytes(input)));
}

std::string HttpUtil::ConvertHeadersBackToHTTPResponse(const std::string& str) {
  return CopyBytes(http_fields::disassemble(Bytes(str)));
}

std::string HttpUtil::ExpandLanguageList(std::string_view language_prefs) {
  const auto expanded = http_preferences::expand_language_list(
      Bytes(language_prefs), DCHECK_IS_ON());
  if constexpr (DCHECK_IS_ON()) {
    for (const auto& violation : expanded.violations) {
      DCHECK(!violation.has_semicolon_or_space);
      DCHECK(!violation.has_non_ascii);
    }
  }
  return CopyBytes(expanded.bytes);
}

std::string HttpUtil::GenerateAcceptLanguageHeader(
    std::string_view raw_language_list) {
  return CopyBytes(http_fields::language_header(Bytes(raw_language_list)));
}

bool HttpUtil::HasStrongValidators(
    HttpVersion version,
    std::optional<std::string_view> etag_header,
    std::optional<std::string_view> last_modified_header,
    std::optional<std::string_view> date_header) {
  return HasValidator(version, etag_header, last_modified_header, date_header,
                      true);
}

bool HttpUtil::HasValidators(
    HttpVersion version,
    std::optional<std::string_view> etag_header,
    std::optional<std::string_view> last_modified_header) {
  return HasValidator(version, etag_header, last_modified_header, std::nullopt,
                      false);
}

// Functions for histogram initialization.  The code 0 is put in the map to
// track status codes that are invalid.
// TODO(gavinp): Greatly prune the collected codes once we learn which
// ones are not sent in practice, to reduce upload size & memory use.

enum {
  HISTOGRAM_MIN_HTTP_STATUS_CODE = 100,
  HISTOGRAM_MAX_HTTP_STATUS_CODE = 599,
};

// static
base::span<const int> HttpUtil::GetStatusCodesForHistogram() {
  static constexpr auto kCodes = []() {
    std::array<int, HISTOGRAM_MAX_HTTP_STATUS_CODE -
                        HISTOGRAM_MIN_HTTP_STATUS_CODE + 2>
        codes;
    codes[0] = 0;
    for (int i = HISTOGRAM_MIN_HTTP_STATUS_CODE;
         i <= HISTOGRAM_MAX_HTTP_STATUS_CODE; ++i) {
      codes[i - HISTOGRAM_MIN_HTTP_STATUS_CODE + 1] = i;
    }
    return codes;
  }();
  return kCodes;
}

// static
int HttpUtil::MapStatusCodeForHistogram(int code) {
  if (HISTOGRAM_MIN_HTTP_STATUS_CODE <= code &&
      code <= HISTOGRAM_MAX_HTTP_STATUS_CODE) {
    return code;
  }
  return 0;
}

HttpUtil::HeadersIterator::HeadersIterator(std::string_view headers,
                                           const std::string& line_delimiter)
    : headers_(headers), delimiters_(line_delimiter) {}

HttpUtil::HeadersIterator::~HeadersIterator() = default;

bool HttpUtil::HeadersIterator::GetNext() {
  const auto field =
      http_fields::read_header(Bytes(headers_), Bytes(delimiters_), cursor_);
  if (!field.found) {
    return false;
  }
  name_begin_ = field.name.begin;
  name_end_ = field.name.end;
  values_begin_ = field.value.begin;
  values_end_ = field.value.end;
  return true;
}

HttpUtil::ValuesIterator::ValuesIterator(std::string_view values,
                                         char delimiter,
                                         bool ignore_empty_values)
    : values_(values),
      ignore_empty_values_(ignore_empty_values),
      delimiter_(delimiter) {}

HttpUtil::ValuesIterator::ValuesIterator(const ValuesIterator& other) = default;
HttpUtil::ValuesIterator::~ValuesIterator() = default;

bool HttpUtil::ValuesIterator::GetNext() {
  const auto bounds =
      http_fields::read_value(Bytes(values_), static_cast<uint8_t>(delimiter_),
                              ignore_empty_values_, cursor_);
  if (bounds.begin == std::string_view::npos) {
    return false;
  }
  value_begin_ = bounds.begin;
  value_end_ = bounds.end;
  return true;
}

HttpUtil::NameValuePairsIterator::NameValuePairsIterator(std::string_view value,
                                                         char delimiter,
                                                         Values optional_values,
                                                         Quotes strict_quotes)
    : props_(value, delimiter),
      values_optional_(optional_values == Values::NOT_REQUIRED),
      strict_quotes_(strict_quotes == Quotes::STRICT_QUOTES) {}

HttpUtil::NameValuePairsIterator::NameValuePairsIterator(
    const NameValuePairsIterator& other) = default;

HttpUtil::NameValuePairsIterator::~NameValuePairsIterator() = default;

bool HttpUtil::NameValuePairsIterator::GetNext() {
  CHECK(valid_);
  if (props_.GetNext()) {
    valid_ = ParseNameValuePair(props_.value());
    if (valid_) {
      return true;
    }
  }
  name_ = {};
  value_ = {};
  unquoted_value_.clear();
  value_is_quoted_ = false;
  return false;
}

bool HttpUtil::NameValuePairsIterator::ParseNameValuePair(
    std::string_view input) {
  const auto param = http_fields::parse_parameter(
      Bytes(input), values_optional_, strict_quotes_);
  if (!param.valid) {
    return false;
  }
  name_ = View(input, param.name);
  value_ = param.has_value ? View(input, param.raw) : std::string_view();
  value_is_quoted_ = param.quoted;
  unquoted_value_ = CopyBytes(param.decoded);
  return true;
}

bool HttpUtil::ParseAcceptEncoding(const std::string& accept_encoding,
                                   std::set<std::string>* allowed_encodings) {
  return ParseCodings(accept_encoding, true, allowed_encodings);
}

bool HttpUtil::ParseContentEncoding(const std::string& content_encoding,
                                    std::set<std::string>* used_encodings) {
  return ParseCodings(content_encoding, false, used_encodings);
}

bool HttpUtil::HeadersContainMultipleCopiesOfField(
    const HttpResponseHeaders& headers,
    const std::string& field_name) {
  size_t it = 0;
  std::optional<std::string_view> field_value =
      headers.EnumerateHeader(&it, field_name);
  if (!field_value) {
    return false;
  }
  // There's at least one `field_name` header.  Check if there are any more
  // such headers, and if so, return true if they have different values.
  std::optional<std::string_view> field_value2;
  while ((field_value2 = headers.EnumerateHeader(&it, field_name))) {
    if (field_value != field_value2) {
      return true;
    }
  }
  return false;
}

}  // namespace net
