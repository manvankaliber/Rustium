// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// The rules for parsing content-types were borrowed from Firefox:
// http://lxr.mozilla.org/mozilla/source/netwerk/base/src/nsURLHelper.cpp#834

#include "net/http/http_util.h"

#include <algorithm>
#include <array>
#include <limits>
#include <optional>
#include <string>
#include <string_view>
#include <utility>

#include "base/check_op.h"
#include "base/compiler_specific.h"
#include "base/containers/span_rust.h"
#include "base/dcheck_is_on.h"
#include "base/strings/strcat.h"
#include "base/strings/string_number_conversions.h"
#include "base/strings/string_tokenizer.h"
#include "base/strings/string_util.h"
#include "base/strings/string_view_util.h"
#include "base/strings/stringprintf.h"
#include "base/time/time.h"
#include "net/base/features.h"
#include "net/base/mime_type_rust_adapter.h"
#include "net/base/mime_util.h"
#include "net/base/parse_number.h"
#include "net/base/url_util.h"
#include "net/http/http_framing.rs.h"
#include "net/http/http_preferences.rs.h"
#include "net/http/http_range_ffi.h"
#include "net/http/http_response_headers.h"
#include "net/http/response_parse.rs.h"
#include "url/gurl.h"

namespace net {

namespace {

template <typename ConstIterator>
void TrimLWSImplementation(ConstIterator* begin, ConstIterator* end) {
  // leading whitespace
  while (*begin < *end && HttpUtil::IsLWS((*begin)[0])) {
    ++(*begin);
  }

  // trailing whitespace
  while (*begin < *end && HttpUtil::IsLWS((*end)[-1])) {
    --(*end);
  }
}

}  // namespace

// HttpUtil -------------------------------------------------------------------

std::string HttpUtil::GenerateRequestLine(std::string_view method,
                                          const GURL& url,
                                          bool is_for_get_to_http_proxy) {
  static constexpr char kSuffix[] = " HTTP/1.1\r\n";
  const std::string path = is_for_get_to_http_proxy
                               ? HttpUtil::SpecForRequest(url)
                               : url.PathForRequest();
  return base::StrCat({method, " ", path, kSuffix});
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
  static constexpr std::array<char[4], 7> kWeekdayName = {
      "Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"};
  static constexpr std::array<char[4], 12> kMonthName = {
      "Jan", "Feb", "Mar", "Apr", "May", "Jun",
      "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"};
  base::Time::Exploded exploded;
  time.UTCExplode(&exploded);
  return base::StringPrintf(
      "%s, %02d %s %04d %02d:%02d:%02d GMT", kWeekdayName[exploded.day_of_week],
      exploded.day_of_month, kMonthName[exploded.month - 1], exploded.year,
      exploded.hour, exploded.minute, exploded.second);
}

namespace {

rust::Slice<const uint8_t> HeaderBytes(std::string_view input) {
  return base::SpanToRustSlice(base::as_byte_span(input));
}

std::string HeaderString(const rust::Vec<uint8_t>& bytes) {
  return std::string(bytes.begin(), bytes.end());
}

bool IsQuote(char c) {
  return c == '"';
}

}  // namespace

bool HttpUtil::IsMethodSafe(std::string_view method) {
  return http_framing::is_safe_method(HeaderBytes(method));
}

bool HttpUtil::IsMethodIdempotent(std::string_view method) {
  return http_framing::is_idempotent(HeaderBytes(method));
}

bool HttpUtil::IsSafeHeader(std::string_view name, std::string_view value) {
  return http_framing::is_safe_header(HeaderBytes(name), HeaderBytes(value));
}

bool HttpUtil::IsValidHeaderName(std::string_view name) {
  return IsToken(name);
}

bool HttpUtil::IsValidHeaderValue(std::string_view value) {
  return http_framing::valid_value(HeaderBytes(value));
}

bool HttpUtil::IsNonCoalescingHeader(std::string_view name) {
  return response_parse::is_non_coalescing(HeaderBytes(name));
}

void HttpUtil::TrimLWS(std::string::const_iterator* begin,
                       std::string::const_iterator* end) {
  TrimLWSImplementation(begin, end);
}

// static
std::string_view HttpUtil::TrimLWS(std::string_view string) {
  size_t begin_offset = 0;
  size_t end_offset = string.size();
  TrimLWS(string, begin_offset, end_offset);
  return string.substr(begin_offset, end_offset - begin_offset);
}

// static
void HttpUtil::TrimLWS(std::string_view string,
                       size_t& begin_offset,
                       size_t& end_offset) {
  // Leading whitespace
  while (begin_offset < end_offset && HttpUtil::IsLWS(string[begin_offset])) {
    ++begin_offset;
  }

  // Trailing whitespace
  while (begin_offset < end_offset && HttpUtil::IsLWS(string[end_offset - 1])) {
    --end_offset;
  }
}

bool HttpUtil::IsTokenChar(char c) {
  return response_parse::is_token_byte(static_cast<uint8_t>(c));
}

bool HttpUtil::IsToken(std::string_view string) {
  return http_framing::is_token(HeaderBytes(string), false);
}

bool HttpUtil::IsParmName(std::string_view str) {
  return http_framing::is_token(HeaderBytes(str), true);
}

std::string HttpUtil::Unquote(std::string_view str) {
  const auto decoded = http_framing::unquote(HeaderBytes(str), false);
  return decoded.valid ? HeaderString(decoded.bytes) : std::string(str);
}

bool HttpUtil::StrictUnquote(std::string_view str, std::string* out) {
  const auto decoded = http_framing::unquote(HeaderBytes(str), true);
  if (!decoded.valid) {
    return false;
  }
  *out = HeaderString(decoded.bytes);
  return true;
}

std::string HttpUtil::Quote(std::string_view str) {
  return HeaderString(http_framing::quote(HeaderBytes(str)));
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
  return HeaderString(http_framing::assemble_headers(HeaderBytes(input)));
}

std::string HttpUtil::ConvertHeadersBackToHTTPResponse(const std::string& str) {
  return HeaderString(http_framing::wire_headers(HeaderBytes(str)));
}

std::string HttpUtil::ExpandLanguageList(std::string_view language_prefs) {
  const auto expanded = http_preferences::expand_language_list(
      HeaderBytes(language_prefs), DCHECK_IS_ON());
  if constexpr (DCHECK_IS_ON()) {
    for (const auto& violation : expanded.violations) {
      DCHECK(!violation.has_semicolon_or_space);
      DCHECK(!violation.has_non_ascii);
    }
  }
  return HeaderString(expanded.bytes);
}

std::string HttpUtil::GenerateAcceptLanguageHeader(
    std::string_view raw_language_list) {
  return HeaderString(http_preferences::generate_accept_language(
      HeaderBytes(raw_language_list)));
}

bool HttpUtil::HasStrongValidators(
    HttpVersion version,
    std::optional<std::string_view> etag_header,
    std::optional<std::string_view> last_modified_header,
    std::optional<std::string_view> date_header) {
  if (version < HttpVersion(1, 1)) {
    return false;
  }

  if (etag_header && !etag_header->empty()) {
    size_t slash = etag_header->find('/');
    if (slash == std::string_view::npos || slash == 0) {
      return true;
    }

    std::string_view trimmed_etag = TrimLWS(etag_header->substr(0, slash));
    if (!base::EqualsCaseInsensitiveASCII(trimmed_etag, "w")) {
      return true;
    }
  }

  base::Time last_modified;
  if (!last_modified_header ||
      !base::Time::FromString(std::string(*last_modified_header).c_str(),
                              &last_modified)) {
    return false;
  }

  base::Time date;
  if (!date_header ||
      !base::Time::FromString(std::string(*date_header).c_str(), &date)) {
    return false;
  }

  // Last-Modified is implicitly weak unless it is at least 60 seconds before
  // the Date value.
  return ((date - last_modified).InSeconds() >= 60);
}

bool HttpUtil::HasValidators(
    HttpVersion version,
    std::optional<std::string_view> etag_header,
    std::optional<std::string_view> last_modified_header) {
  if (version < HttpVersion(1, 0)) {
    return false;
  }

  base::Time last_modified;
  // Have to construct a C-style string here, since that's what
  // base::Time::FromString requires.
  if (last_modified_header &&
      base::Time::FromString(std::string(*last_modified_header).c_str(),
                             &last_modified)) {
    return true;
  }

  // It is OK to consider an empty string in etag_header to be a missing header
  // since valid ETags are always quoted-strings (see RFC 2616 3.11) and thus
  // empty ETags aren't empty strings (i.e., an empty ETag might be "\"\"").
  return version >= HttpVersion(1, 1) && etag_header && !etag_header->empty();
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

// BNF from section 4.2 of RFC 2616:
//
//   message-header = field-name ":" [ field-value ]
//   field-name     = token
//   field-value    = *( field-content | LWS )
//   field-content  = <the OCTETs making up the field-value
//                     and consisting of either *TEXT or combinations
//                     of token, separators, and quoted-string>
//

HttpUtil::HeadersIterator::HeadersIterator(std::string_view headers,
                                           const std::string& line_delimiter)
    : headers_(headers),
      // It's important to use `headers_` here rather than `headers`, since
      // subtracting two string_view::iterators from each other is not
      // guaranteed to work, if they're from different string_views, even if one
      // is a copy of the other. Note that StringViewTokenizer uses iterators to
      // the passed in string_view, rather than a copying it.
      lines_(headers_, line_delimiter) {}

HttpUtil::HeadersIterator::~HeadersIterator() = default;

bool HttpUtil::HeadersIterator::GetNext() {
  while (lines_.GetNext()) {
    // Since `tokenizer_` was constructed using `headers_`, this is subtracting
    // iterators for the exact same string_view, rather than to two copies of
    // the same string_view, so is safe.
    name_begin_ = lines_.token_begin() - headers_.begin();
    values_end_ = lines_.token_end() - headers_.begin();

    // Colon index, relative to start of line.
    size_t colon = lines_.token().find(':');
    if (colon == std::string_view::npos) {
      continue;  // skip malformed header
    }
    // Adjust colon to be relative to start of headers.
    colon += name_begin_;

    name_end_ = colon;

    // If the name starts with LWS, it is an invalid line.
    // Leading LWS implies a line continuation, and these should have
    // already been joined by AssembleRawHeaders().
    if (name_begin_ == name_end_ || IsLWS(headers_[name_begin_])) {
      continue;
    }

    TrimLWS(headers_, name_begin_, name_end_);
    CHECK_LT(name_begin_, name_end_);
    if (!IsToken(headers_.substr(name_begin_, name_end_ - name_begin_))) {
      continue;  // skip malformed header
    }

    values_begin_ = colon + 1;
    TrimLWS(headers_, values_begin_, values_end_);

    // if we got a header name, then we are done.
    return true;
  }
  return false;
}

HttpUtil::ValuesIterator::ValuesIterator(std::string_view values,
                                         char delimiter,
                                         bool ignore_empty_values)
    : values_(values),
      ignore_empty_values_(ignore_empty_values),
      // It's important to use `values_` here rather than `value`, since
      // subtracting two string_view::iterators from each other is not
      // guaranteed to work, if they're from different string_views, even if one
      // is a copy of the other. Note that StringViewTokenizer uses iterators to
      // the passed in string_view, rather than a copying it.
      tokenizer_(values_, std::string(1, delimiter)) {
  tokenizer_.set_quote_chars("\"");
  // Could set this unconditionally, since code below has to check for empty
  // values after trimming, anyways, but may provide a minor performance
  // improvement.
  if (!ignore_empty_values_) {
    tokenizer_.set_options(base::StringTokenizer::RETURN_EMPTY_TOKENS);
  }
}

HttpUtil::ValuesIterator::ValuesIterator(const ValuesIterator& other) = default;

HttpUtil::ValuesIterator::~ValuesIterator() = default;

bool HttpUtil::ValuesIterator::GetNext() {
  while (tokenizer_.GetNext()) {
    // Since `tokenizer_` was constructed using `values_`, this is subtracting
    // iterators for the exact same string_view, rather than to two copies of
    // the same string_view, so is safe.
    value_begin_ = tokenizer_.token_begin() - values_.begin();
    value_end_ = tokenizer_.token_end() - values_.begin();
    TrimLWS(values_, value_begin_, value_end_);

    if (!ignore_empty_values_ || value_begin_ != value_end_) {
      return true;
    }
  }
  return false;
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

// We expect properties to be formatted as one of:
//   name="value"
//   name='value'
//   name='\'value\''
//   name=value
//   name = value
//   name (if values_optional_ is true)
// Due to buggy implementations found in some embedded devices, we also
// accept values with missing close quotemark (http://crbug.com/39836):
//   name="value
bool HttpUtil::NameValuePairsIterator::GetNext() {
  CHECK(valid_);
  // Not an error, but nothing left to do.
  if (props_.GetNext()) {
    // State only becomes invalid if there's another element, but parsing it
    // fails.
    valid_ = ParseNameValuePair(props_.value());
    if (valid_) {
      return true;
    }
  }

  // Clear all fields when returning false, regardless of whether `valid` is
  // true or not, since any populated data is no longer valid.
  name_ = std::string_view();
  value_ = std::string_view();
  unquoted_value_.clear();
  value_is_quoted_ = false;
  return false;
}

bool HttpUtil::NameValuePairsIterator::ParseNameValuePair(
    std::string_view name_value_pair) {
  // Scan for the equals sign.
  const size_t equals = name_value_pair.find('=');
  if (equals == 0) {
    return false;  // Malformed, no name
  }
  const bool has_value = (equals != std::string_view::npos);
  if (!has_value && !values_optional_) {
    return false;  // Malformed, no equals sign and values are required
  }

  // Make `name_` everything up until the equals sign.
  name_ = TrimLWS(name_value_pair.substr(0, equals));
  // Clear rest of state.
  value_ = std::string_view();
  value_is_quoted_ = false;
  unquoted_value_.clear();

  // If there is a value, do additional checking and calculate the value.
  if (has_value) {
    // Check that no quote appears before the equals sign.
    if (std::ranges::any_of(name_, IsQuote)) {
      return false;
    }

    // Value consists of everything after the equals sign, with whitespace
    // trimmed.
    value_ = TrimLWS(name_value_pair.substr(equals + 1));
    if (value_.empty()) {
      // Malformed; value is empty
      return false;
    }
  }

  if (has_value && IsQuote(value_.front())) {
    value_is_quoted_ = true;

    if (strict_quotes_) {
      return HttpUtil::StrictUnquote(value_, &unquoted_value_);
    }

    // Trim surrounding quotemarks off the value
    if (value_.front() != value_.back() || value_.size() == 1) {
      // NOTE: This is not as graceful as it sounds:
      // * quoted-pairs will no longer be unquoted
      //   (["\"hello] should give ["hello]).
      // * Does not detect when the final quote is escaped
      //   (["value\"] should give [value"])
      value_is_quoted_ = false;
      value_ = value_.substr(1);  // Gracefully recover from mismatching quotes.
    } else {
      // Do not store iterators into this. See declaration of `unquoted_value_`.
      unquoted_value_ = HttpUtil::Unquote(value_);
    }
  }

  return true;
}

namespace {

bool ParseEncodingList(std::string_view input,
                       bool accept,
                       std::set<std::string>* encodings) {
  DCHECK(encodings);
  const auto parsed =
      http_preferences::parse_encodings(HeaderBytes(input), accept);
  if (!parsed.replace) {
    return false;
  }

  encodings->clear();
  std::string_view bytes;
  if (!parsed.bytes.empty()) {
    // SAFETY: The view covers exactly the live Rust vector's bytes.
    bytes = UNSAFE_BUFFERS(
        std::string_view(reinterpret_cast<const char*>(parsed.bytes.data()),
                         parsed.bytes.size()));
  }
  for (size_t length : parsed.lengths) {
    encodings->emplace(bytes.substr(0, length));
    bytes.remove_prefix(length);
  }
  return parsed.valid;
}

}  // namespace

bool HttpUtil::ParseAcceptEncoding(const std::string& accept_encoding,
                                   std::set<std::string>* allowed_encodings) {
  return ParseEncodingList(accept_encoding, true, allowed_encodings);
}

bool HttpUtil::ParseContentEncoding(const std::string& content_encoding,
                                    std::set<std::string>* used_encodings) {
  return ParseEncodingList(content_encoding, false, used_encodings);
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
