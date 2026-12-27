// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// The rules for header parsing were borrowed from Firefox:
// http://lxr.mozilla.org/seamonkey/source/netwerk/protocol/http/src/nsHttpResponseHead.cpp
// The rules for parsing content-types were also borrowed from Firefox:
// http://lxr.mozilla.org/mozilla/source/netwerk/base/src/nsURLHelper.cpp#834

#include "net/http/http_response_headers.h"

#include <algorithm>
#include <limits>
#include <memory>
#include <optional>
#include <ranges>
#include <string_view>
#include <utility>

#include "base/byte_size.h"
#include "base/compiler_specific.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/logging.h"
#include "base/metrics/histogram_macros.h"
#include "base/numerics/checked_math.h"
#include "base/numerics/safe_conversions.h"
#include "base/pickle.h"
#include "base/strings/strcat.h"
#include "base/strings/string_util.h"
#include "base/time/time.h"
#include "base/trace_event/trace_event.h"
#include "base/values.h"
#include "net/base/features.h"
#include "net/http/http_byte_range.h"
#include "net/http/http_log_util.h"
#include "net/http/http_response_headers_rust.rs.h"
#include "net/http/response_cache.rs.h"
#include "net/http/http_status_code.h"
#include "net/http/http_util.h"
#include "net/http/structured_headers.h"
#include "net/log/net_log_capture_mode.h"
#include "net/log/net_log_values.h"
#include "third_party/rust/cxx/v1/cxx.h"

using base::Time;

namespace net {

//-----------------------------------------------------------------------------

namespace {

constexpr char kActivateStorageAccessHeader[] = "activate-storage-access";

ALWAYS_INLINE bool HasEmbeddedNulls(std::string_view str) {
  // `str.contains()` fails to be inlined on Android 32-bit builds, making this
  // check expensive.
  return std::char_traits<char>::find(str.data(), str.size(), '\0') != nullptr;
}

ALWAYS_INLINE void CheckDoesNotHaveEmbeddedNulls(std::string_view str) {
  // Care needs to be taken when adding values to the raw headers string to
  // make sure it does not contain embeded NULLs. Any embeded '\0' may be
  // understood as line terminators and change how header lines get tokenized.
  CHECK(!HasEmbeddedNulls(str));
}

rust::Slice<const uint8_t> Bytes(std::string_view input) {
  return base::SpanToRustSlice(base::as_byte_span(input));
}

rust::Slice<const response_headers_rust::Header> Fields(
    const rust::Vec<response_headers_rust::Header>& headers) {
  return rust::Slice<const response_headers_rust::Header>(headers);
}

}  // namespace

//-----------------------------------------------------------------------------

HttpResponseHeaders::Builder::Builder(HttpVersion version,
                                      std::string_view status)
    : version_(version), status_(status) {
  DCHECK(version == HttpVersion(1, 0) || version == HttpVersion(1, 1) ||
         version == HttpVersion(2, 0));
}

HttpResponseHeaders::Builder::~Builder() = default;

scoped_refptr<HttpResponseHeaders> HttpResponseHeaders::Builder::Build() {
  return base::MakeRefCounted<HttpResponseHeaders>(BuilderPassKey(), version_,
                                                   status_, headers_);
}

HttpResponseHeaders::HttpResponseHeaders(std::string_view raw_input)
    : response_code_(-1) {
  Parse(raw_input);

  // As it happens right now, there aren't double-constructions of response
  // headers using this constructor, so our counts should also be accurate,
  // without instantiating the histogram in two places.  It is also
  // important that this histogram not collect data in the other
  // constructor, which rebuilds an histogram from a pickle, since
  // that would actually create a double call between the original
  // HttpResponseHeader that was serialized, and initialization of the
  // new object from that pickle.
  std::optional<HttpStatusCode> status_code =
      TryToGetHttpStatusCode(response_code_);
  if (status_code.has_value()) {
    UMA_HISTOGRAM_ENUMERATION("Net.HttpResponseCode2", status_code.value(),
                              net::HttpStatusCode::HTTP_STATUS_CODE_MAX);
  }
}

HttpResponseHeaders::HttpResponseHeaders(base::PickleIterator* iter)
    : response_code_(-1) {
  std::string raw_input;
  if (iter->ReadString(&raw_input))
    Parse(raw_input);
}

HttpResponseHeaders::HttpResponseHeaders(
    BuilderPassKey,
    HttpVersion version,
    std::string_view status,
    base::span<const std::pair<std::string_view, std::string_view>> headers)
    : http_version_(version) {
  auto formatted = response_headers_rust::parse_status(Bytes(status));
  if (formatted.missing) {
    DVLOG(1) << "missing response status number; assuming 200";
  }
  if (formatted.text_has_null) {
    CheckDoesNotHaveEmbeddedNulls(status);
  }
  response_code_ = formatted.code;
  CHECK_LE(version.major_value(), 9);
  CHECK_LE(version.minor_value(), 9);

  // The byte views borrow the caller's fields for one synchronous call.
  // Reserve space for HTTP/x.y, the status suffix, and two null terminators.
  base::CheckedNumeric<size_t> size = 10;
  size += formatted.suffix.size();
  absl::InlinedVector<response_headers_rust::Field, 40> fields;
  fields.reserve(headers.size());
  for (const auto& [key, value] : headers) {
    CheckDoesNotHaveEmbeddedNulls(key);
    CheckDoesNotHaveEmbeddedNulls(value);
    fields.push_back({Bytes(key), Bytes(value)});
    size += key.size();
    size += value.size();
    size += 2;
  }
  // Rust receives initialized writable memory and builds the field index in
  // the same pass that fills the final string. No uninitialized span crosses
  // the CXX boundary.
  raw_headers_.resize(size.ValueOrDie());
  auto output = base::as_writable_byte_span(raw_headers_);
  parsed_ = response_headers_rust::build_response(
      rust::Slice<uint8_t>(output), version.major_value(),
      version.minor_value(), rust::Slice<const uint8_t>(formatted.suffix),
      rust::Slice<const response_headers_rust::Field>(fields));
}

scoped_refptr<HttpResponseHeaders> HttpResponseHeaders::TryToCreate(
    std::string_view headers) {
  // Reject strings with nulls.
  if (HasEmbeddedNulls(headers) ||
      headers.size() > std::numeric_limits<int>::max()) {
    return nullptr;
  }

  return base::MakeRefCounted<HttpResponseHeaders>(
      HttpUtil::AssembleRawHeaders(headers));
}

scoped_refptr<HttpResponseHeaders> HttpResponseHeaders::TryToCreateForDataURL(
    std::string_view content_type) {
  // Reject strings with nulls.
  if (HasEmbeddedNulls(content_type) ||
      content_type.size() > std::numeric_limits<int>::max()) {
    return nullptr;
  }

  constexpr char kStatusLineAndHeaderName[] = "HTTP/1.1 200 OK\0Content-Type:";
  std::string raw_headers =
      base::StrCat({std::string_view(kStatusLineAndHeaderName,
                                     sizeof(kStatusLineAndHeaderName) - 1),
                    content_type, std::string_view("\0\0", 2)});

  return base::MakeRefCounted<HttpResponseHeaders>(raw_headers);
}

void HttpResponseHeaders::Persist(base::Pickle* pickle,
                                  PersistOptions options) {
  if (options == PERSIST_RAW) {
    pickle->WriteString(raw_headers_);
    return;
  }
  auto serialized = Serialize(options);
  pickle->WriteData(base::span<const uint8_t>(serialized));
}

std::vector<uint8_t> HttpResponseHeaders::SerializeForMojoIpc() const {
  auto bytes = Serialize(PERSIST_SANS_COOKIES);
  return std::vector<uint8_t>(bytes.begin(), bytes.end());
}

void HttpResponseHeaders::Update(const HttpResponseHeaders& new_headers) {
  DCHECK(new_headers.response_code() == HTTP_NOT_MODIFIED ||
         new_headers.response_code() == HTTP_PARTIAL_CONTENT);

  Reparse(response_headers_rust::update_headers(
      Bytes(raw_headers_), Fields(parsed_), Bytes(new_headers.raw_headers_),
      Fields(new_headers.parsed_)));
}

void HttpResponseHeaders::Reparse(rust::Vec<uint8_t> raw) {
  raw_headers_.clear();
  parsed_.clear();
  Parse(base::as_string_view(base::span<const uint8_t>(raw)));
}

void HttpResponseHeaders::RemoveHeader(std::string_view name) {
  Reparse(response_headers_rust::edit_header(
      Bytes(raw_headers_), Fields(parsed_), response_headers_rust::Edit::Remove,
      Bytes(name), Bytes("")));
}

void HttpResponseHeaders::RemoveHeaders(
    const std::vector<std::string>& header_names) {
  Reparse(response_headers_rust::remove_headers(Bytes(raw_headers_),
                                                Fields(parsed_), header_names));
}

void HttpResponseHeaders::RemoveHeaderLine(const std::string& name,
                                           const std::string& value) {
  Reparse(response_headers_rust::edit_header(
      Bytes(raw_headers_), Fields(parsed_),
      response_headers_rust::Edit::RemoveLine, Bytes(name), Bytes(value)));
}

void HttpResponseHeaders::AddHeader(std::string_view name,
                                    std::string_view value) {
  DCHECK(HttpUtil::IsValidHeaderName(name));
  DCHECK(HttpUtil::IsValidHeaderValue(value));
  Reparse(response_headers_rust::edit_header(
      Bytes(raw_headers_), Fields(parsed_), response_headers_rust::Edit::Append,
      Bytes(name), Bytes(value)));
}

void HttpResponseHeaders::SetHeader(std::string_view name,
                                    std::string_view value) {
  DCHECK(HttpUtil::IsValidHeaderName(name));
  DCHECK(HttpUtil::IsValidHeaderValue(value));
  Reparse(response_headers_rust::edit_header(
      Bytes(raw_headers_), Fields(parsed_), response_headers_rust::Edit::Set,
      Bytes(name), Bytes(value)));
}

void HttpResponseHeaders::AddCookie(std::string_view cookie_string) {
  AddHeader("Set-Cookie", cookie_string);
}

void HttpResponseHeaders::ReplaceStatusLine(const std::string& new_status) {
  CheckDoesNotHaveEmbeddedNulls(new_status);
  Reparse(response_headers_rust::replace_status(
      Bytes(raw_headers_), Fields(parsed_), Bytes(new_status)));
}

void HttpResponseHeaders::UpdateWithNewRange(const HttpByteRange& byte_range,
                                             int64_t resource_size,
                                             bool replace_status_line) {
  DCHECK(byte_range.IsValid());
  DCHECK(byte_range.HasFirstBytePosition());
  DCHECK(byte_range.HasLastBytePosition());

  Reparse(response_headers_rust::update_range(
      Bytes(raw_headers_), Fields(parsed_), byte_range.first_byte_position(),
      byte_range.last_byte_position(), resource_size, replace_status_line));
}

void HttpResponseHeaders::Parse(std::string_view raw_input) {
  DCHECK(parsed_.empty());
  auto response =
      response_headers_rust::parse_response(Bytes(raw_input), raw_headers_);
  parsed_ = std::move(response.fields);
  response_code_ = response.code;
  http_version_ = HttpVersion(response.major, response.minor);
  switch (response.version_error) {
    case 1:
      DVLOG(1) << "missing status line";
      break;
    case 2:
      DVLOG(1) << "missing version";
      break;
    case 3:
      DVLOG(1) << "malformed version";
      break;
    case 4:
      DVLOG(1) << "malformed version number";
      break;
  }
  if (response.version_changed) {
    DVLOG(1) << "assuming HTTP/" << response.major << "." << response.minor;
  }
  if (response.no_status) {
    DVLOG(1) << "missing response status; assuming 200 OK";
  } else if (response.missing_code) {
    DVLOG(1) << "missing response status number; assuming 200";
  }
}

std::optional<std::string> HttpResponseHeaders::GetNormalizedHeader(
    std::string_view name) const {
  // If you hit this assertion, please use EnumerateHeader instead!
  DCHECK(!HttpUtil::IsNonCoalescingHeader(name));

  auto result = response_headers_rust::normalized(Bytes(raw_headers_),
                                                  Fields(parsed_), Bytes(name));
  if (!result.found) {
    return std::nullopt;
  }
  return std::string(result.bytes.begin(), result.bytes.end());
}

std::string HttpResponseHeaders::GetStatusLine() const {
  // copy up to the null byte.
  return std::string(raw_headers_.c_str());
}

std::string HttpResponseHeaders::GetStatusText() const {
  auto text = response_headers_rust::status_text(Bytes(raw_headers_));
  return text.empty() ? std::string() : std::string(text.begin(), text.end());
}

bool HttpResponseHeaders::EnumerateHeaderLines(size_t* iter,
                                               std::string* name,
                                               std::string* value) const {
  ParsedHeader line{};
  size_t next = response_headers_rust::next_line(Fields(parsed_), *iter, line);
  if (next == std::string::npos) {
    return false;
  }
  DCHECK(!line.is_continuation());
  name->assign(header_name(line));
  value->assign(header_value(line));
  *iter = next;
  return true;
}

std::optional<std::string_view> HttpResponseHeaders::EnumerateHeader(
    size_t* iter,
    std::string_view name) const {
  ParsedHeader entry{};
  size_t next =
      response_headers_rust::next_entry(Bytes(raw_headers_), Fields(parsed_),
                                        iter ? *iter : 0, Bytes(name), entry);
  if (next == std::string::npos) {
    return std::nullopt;
  }
  if (iter) {
    *iter = next;
  }
  return header_value(entry);
}

bool HttpResponseHeaders::EnumerateHeader(size_t* iter,
                                          std::string_view name,
                                          std::string* value) const {
  std::optional<std::string_view> result = EnumerateHeader(iter, name);
  if (!result) {
    value->clear();
    return false;
  }
  value->assign(*result);
  return true;
}

bool HttpResponseHeaders::HasHeaderValue(std::string_view name,
                                         std::string_view value) const {
  return response_headers_rust::has_value(Bytes(raw_headers_), Fields(parsed_),
                                          Bytes(name), Bytes(value));
}

bool HttpResponseHeaders::HasHeader(std::string_view name) const {
  return FindHeader(0, name) != std::string::npos;
}

HttpResponseHeaders::~HttpResponseHeaders() = default;

size_t HttpResponseHeaders::FindHeader(size_t from,
                                       std::string_view search) const {
  return response_headers_rust::find_header(
      Bytes(raw_headers_), Fields(parsed_), from, Bytes(search));
}

std::optional<base::TimeDelta> HttpResponseHeaders::ParseSeconds(
    std::string_view value) const {
  const auto result = response_headers_rust::parse_seconds(
      Bytes(value), base::TimeDelta::FiniteMax().InSeconds());
  if (!result.valid) {
    return std::nullopt;
  }
  return base::Seconds(result.seconds);
}

std::string_view HttpResponseHeaders::subrange(size_t begin, size_t end) const {
  return std::string_view(raw_headers_).substr(begin, end - begin);
}

rust::Vec<uint8_t> HttpResponseHeaders::Serialize(
    PersistOptions options) const {
  CHECK(options != PERSIST_RAW);

  static_assert(PERSIST_SANS_COOKIES == 1 && PERSIST_SANS_CHALLENGES == 2 &&
                PERSIST_SANS_HOP_BY_HOP == 4 &&
                PERSIST_SANS_NON_CACHEABLE == 8 && PERSIST_SANS_RANGES == 16 &&
                PERSIST_SANS_SECURITY_STATE == 32);
  return response_headers_rust::serialize(Bytes(raw_headers_), Fields(parsed_),
                                          options);
}

std::string_view HttpResponseHeaders::header_name(
    const ParsedHeader& parsed) const {
  return subrange(parsed.name_begin, parsed.name_end);
}

std::string_view HttpResponseHeaders::header_value(
    const ParsedHeader& parsed) const {
  return subrange(parsed.value_begin, parsed.value_end);
}

std::optional<base::TimeDelta>
HttpResponseHeaders::GetCacheControlHeaderValueForTesting(
    const std::string_view directive) const {
  size_t iter = 0;
  while (auto value = EnumerateHeader(&iter, kCacheControl)) {
    const std::optional<std::string_view> directive_value = base::RemovePrefix(
        *value, directive, base::CompareCase::INSENSITIVE_ASCII);
    if (directive_value.has_value()) {
      const auto delta = ParseSeconds(*directive_value);
      if (delta.has_value()) {
        return delta;
      }
    }
  }
  return std::nullopt;
}

void HttpResponseHeaders::GetMimeTypeAndCharset(std::string* mime_type,
                                                std::string* charset) const {
  mime_type->clear();
  charset->clear();

  std::optional<std::string> combined_value =
      GetNormalizedHeader("content-type");
  if (!combined_value) {
    return;
  }

  bool had_charset = false;
  HttpUtil::ValuesIterator it(*combined_value, ',',
                              /*ignore_empty_values=*/true);
  while (it.GetNext()) {
    HttpUtil::ParseContentType(it.value(), mime_type, charset, &had_charset,
                               /*boundary=*/nullptr);
  }
}

bool HttpResponseHeaders::GetMimeType(std::string* mime_type) const {
  std::string unused;
  GetMimeTypeAndCharset(mime_type, &unused);
  return !mime_type->empty();
}

bool HttpResponseHeaders::GetCharset(std::string* charset) const {
  std::string unused;
  GetMimeTypeAndCharset(&unused, charset);
  return !charset->empty();
}

bool HttpResponseHeaders::IsRedirect(std::string* location) const {
  auto result = response_headers_rust::redirect_location(
      Bytes(raw_headers_), Fields(parsed_), response_code_,
      location != nullptr);
  if (result.found && location) {
    location->assign(result.bytes.begin(), result.bytes.end());
  }
  return result.found;
}

bool HttpResponseHeaders::HasStorageAccessRetryHeader(
    const std::string* expected_origin) const {
  std::optional<std::string> header_value =
      GetNormalizedHeader(kActivateStorageAccessHeader);
  if (!header_value) {
    return false;
  }
  const std::optional<structured_headers::ParameterizedItem> item =
      structured_headers::ParseItem(*header_value);
  if (!item) {
    return false;
  }
  if (const std::string* token = item->item.GetIfToken();
      !token || *token != "retry") {
    return false;
  }
  return std::ranges::any_of(
      item->params, [&](const auto& key_and_value) -> bool {
        const auto& [key, value] = key_and_value;
        if (key != "allowed-origin") {
          return false;
        }
        if (const std::string* token = value.GetIfToken();
            token && *token == "*") {
          return true;
        }
        if (!expected_origin) {
          return false;
        }
        const std::string* string = value.GetIfString();
        return string && *string == *expected_origin;
      });
}

// static
bool HttpResponseHeaders::IsRedirectResponseCode(int response_code) {
  return response_headers_rust::redirect_code(response_code);
}

// From RFC 2616 section 13.2.4:
//
// The calculation to determine if a response has expired is quite simple:
//
//   response_is_fresh = (freshness_lifetime > current_age)
//
// Of course, there are other factors that can force a response to always be
// validated or re-fetched.
//
// From RFC 5861 section 3, a stale response may be used while revalidation is
// performed in the background if
//
//   freshness_lifetime + stale_while_revalidate > current_age
//
ValidationType HttpResponseHeaders::RequiresValidation(
    Time request_time,
    Time response_time,
    Time current_time) const {
  FreshnessLifetimes lifetimes = GetFreshnessLifetimes(response_time);
  if (lifetimes.freshness.is_zero() && lifetimes.staleness.is_zero())
    return VALIDATION_SYNCHRONOUS;

  base::TimeDelta age =
      GetCurrentAge(request_time, response_time, current_time);

  switch (response_headers_rust::validation_type(
      lifetimes.freshness.InMicroseconds(),
      lifetimes.staleness.InMicroseconds(), age.InMicroseconds())) {
    case 0:
      return VALIDATION_NONE;
    case 1:
      return VALIDATION_ASYNCHRONOUS;
    default:
      return VALIDATION_SYNCHRONOUS;
  }
}

HttpResponseHeaders::FreshnessLifetimes
HttpResponseHeaders::GetFreshnessLifetimes(Time response_time) const {
  auto plan = response_headers_rust::freshness(
      Bytes(raw_headers_), Fields(parsed_), response_code_,
      base::TimeDelta::FiniteMax().InSeconds());
  if (plan.check_immutable &&
      !base::FeatureList::IsEnabled(features::kCacheControlImmutable)) {
    return {};
  }
  // Keep the native permissive HTTP date parser and saturated time arithmetic.
  // Explicit max-age and no-cache decisions require no date parsing.
  if (plan.lookup_dates) {
    const Time date = GetDateValue().value_or(response_time);
    const auto expires = GetExpiresValue();
    const auto modified = !expires && plan.consider_modified
                              ? GetLastModifiedValue()
                              : std::nullopt;
    response_headers_rust::apply_dates(
        plan, response_code_, expires.has_value(),
        expires ? (*expires - date).InMicroseconds() : 0, modified.has_value(),
        modified ? (date - *modified).InMicroseconds() : 0);
  }
  FreshnessLifetimes lifetimes;
  lifetimes.freshness = base::Microseconds(plan.micros);
  lifetimes.staleness = base::Seconds(plan.stale_seconds);
  return lifetimes;
}

// From RFC 7234 section 4.2.3:
//
// The following data is used for the age calculation:
//
//    age_value
//
//       The term "age_value" denotes the value of the Age header field
//       (Section 5.1), in a form appropriate for arithmetic operation; or
//       0, if not available.
//
//    date_value
//
//       The term "date_value" denotes the value of the Date header field,
//       in a form appropriate for arithmetic operations.  See Section
//       7.1.1.2 of [RFC7231] for the definition of the Date header field,
//       and for requirements regarding responses without it.
//
//    now
//
//       The term "now" means "the current value of the clock at the host
//       performing the calculation".  A host ought to use NTP ([RFC5905])
//       or some similar protocol to synchronize its clocks to Coordinated
//       Universal Time.
//
//    request_time
//
//       The current value of the clock at the host at the time the request
//       resulting in the stored response was made.
//
//    response_time
//
//       The current value of the clock at the host at the time the
//       response was received.
//
//    The age is then calculated as
//
//     apparent_age = max(0, response_time - date_value);
//     response_delay = response_time - request_time;
//     corrected_age_value = age_value + response_delay;
//     corrected_initial_age = max(apparent_age, corrected_age_value);
//     resident_time = now - response_time;
//     current_age = corrected_initial_age + resident_time;
//
base::TimeDelta HttpResponseHeaders::GetCurrentAge(Time request_time,
                                                   Time response_time,
                                                   Time current_time) const {
  // If there is no Date header, then assume that the server response was
  // generated at the time when we received the response.
  Time date_value = GetDateValue().value_or(response_time);

  // If there is no Age header, then assume age is zero.
  base::TimeDelta age_value = GetAgeValue().value_or(base::TimeDelta());

  base::TimeDelta corrected_initial_age =
      base::Microseconds(response_headers_rust::corrected_initial_age(
          (response_time - date_value).InMicroseconds(),
          age_value.InMicroseconds(),
          (response_time - request_time).InMicroseconds()));
  base::TimeDelta resident_time = current_time - response_time;
  base::TimeDelta current_age = corrected_initial_age + resident_time;

  return current_age;
}

std::optional<base::TimeDelta> HttpResponseHeaders::GetMaxAgeValue() const {
  return GetCacheControlHeaderValueForTesting(kMaxAge);
}

std::optional<base::TimeDelta> HttpResponseHeaders::GetAgeValue() const {
  const int64_t seconds =
      response_headers_rust::age_seconds(Bytes(raw_headers_), Fields(parsed_));
  return seconds < 0 ? std::nullopt
                     : std::make_optional(base::Seconds(seconds));
}

std::optional<Time> HttpResponseHeaders::GetDateValue() const {
  return GetTimeValuedHeader("Date");
}

std::optional<Time> HttpResponseHeaders::GetLastModifiedValue() const {
  return GetTimeValuedHeader("Last-Modified");
}

std::optional<Time> HttpResponseHeaders::GetExpiresValue() const {
  return GetTimeValuedHeader("Expires");
}

std::optional<base::TimeDelta>
HttpResponseHeaders::GetStaleWhileRevalidateValue() const {
  return GetCacheControlHeaderValueForTesting(kStaleWhileRevalidate);
}

std::optional<Time> HttpResponseHeaders::GetTimeValuedHeader(
    const std::string& name) const {
  std::optional<std::string_view> value;
  if (!(value = EnumerateHeader(nullptr, name))) {
    return std::nullopt;
  }

  // In case of parsing the Expires header value, an invalid string 0 should be
  // treated as expired according to the RFC 9111 section 5.3 as below:
  //
  // > A cache recipient MUST interpret invalid date formats, especially the
  // > value "0", as representing a time in the past (i.e., "already expired").
  if (name == "Expires" &&
      response_cache::is_expired_expires_value(Bytes(*value))) {
    return Time::Min();
  }

  // When parsing HTTP dates it's beneficial to default to GMT because:
  // 1. RFC2616 3.3.1 says times should always be specified in GMT
  // 2. Only counter-example incorrectly appended "UTC" (crbug.com/153759)
  // 3. When adjusting cookie expiration times for clock skew
  //    (crbug.com/135131) this better matches our cookie expiration
  //    time parser which ignores timezone specifiers and assumes GMT.
  // 4. This is exactly what Firefox does.
  // TODO(pauljensen): The ideal solution would be to return std::nullopt if the
  // timezone could not be understood so as to avoid making other calculations
  // based on an incorrect time.  This would require modifying the time
  // library or duplicating the code. (http://crbug.com/158327)
  Time result;
  return Time::FromUTCString(std::string(*value).c_str(), &result)
             ? std::make_optional(result)
             : std::nullopt;
}

// We accept the first value of "close" or "keep-alive" in a Connection or
// Proxy-Connection header, in that order. Obeying "keep-alive" in HTTP/1.1 or
// "close" in 1.0 is not strictly standards-compliant, but we'd like to
// avoid looking at the Proxy-Connection header whenever it is reasonable to do
// so.
// TODO(ricea): Measure real-world usage of the "Proxy-Connection" header,
// with a view to reducing support for it in order to make our Connection header
// handling more RFC 7230 compliant.
bool HttpResponseHeaders::IsKeepAlive() const {
  return response_headers_rust::is_keep_alive(
      Bytes(raw_headers_), Fields(parsed_), http_version_.major_value(),
      http_version_.minor_value());
}

bool HttpResponseHeaders::HasStrongValidators() const {
  return HttpUtil::HasStrongValidators(
      GetHttpVersion(), EnumerateHeader(nullptr, "etag"),
      EnumerateHeader(nullptr, "Last-Modified"),
      EnumerateHeader(nullptr, "Date"));
}

bool HttpResponseHeaders::HasValidators() const {
  return HttpUtil::HasValidators(GetHttpVersion(),
                                 EnumerateHeader(nullptr, "etag"),
                                 EnumerateHeader(nullptr, "Last-Modified"));
}

// From RFC 2616:
// Content-Length = "Content-Length" ":" 1*DIGIT
std::optional<base::ByteSize> HttpResponseHeaders::GetContentLength() const {
  std::optional<int64_t> result = GetInt64HeaderValue("content-length");
  if (result.has_value()) {
    // Despite the name, GetInt64HeaderValue() never returns a negative.
    return base::ByteSize(base::checked_cast<uint64_t>(result.value()));
  }
  return std::nullopt;
}

std::optional<int64_t> HttpResponseHeaders::GetInt64HeaderValue(
    std::string_view header) const {
  const int64_t value = response_headers_rust::integer_value(
      Bytes(raw_headers_), Fields(parsed_), Bytes(header));
  return value < 0 ? std::nullopt : std::make_optional(value);
}

bool HttpResponseHeaders::GetContentRangeFor206(
    int64_t* first_byte_position,
    int64_t* last_byte_position,
    int64_t* instance_length) const {
  size_t iter = 0;
  std::optional<std::string_view> content_range =
      EnumerateHeader(&iter, kContentRange);
  if (!content_range) {
    *first_byte_position = *last_byte_position = *instance_length = -1;
    return false;
  }

  return HttpUtil::ParseContentRangeHeaderFor206(
      *content_range, first_byte_position, last_byte_position, instance_length);
}

base::DictValue HttpResponseHeaders::NetLogParams(
    NetLogCaptureMode capture_mode) const {
  base::DictValue dict;
  base::ListValue headers;
  headers.Append(NetLogStringValue(GetStatusLine()));
  size_t iterator = 0;
  std::string name;
  std::string value;
  while (EnumerateHeaderLines(&iterator, &name, &value)) {
    std::string log_value =
        ElideHeaderValueForNetLog(capture_mode, name, value);
    headers.Append(NetLogStringValue(base::StrCat({name, ": ", log_value})));
  }
  dict.Set("headers", std::move(headers));
  return dict;
}

bool HttpResponseHeaders::IsChunkEncoded() const {
  // Ignore spurious chunked responses from HTTP/1.0 servers and proxies.
  return GetHttpVersion() >= HttpVersion(1, 1) &&
         HasHeaderValue("Transfer-Encoding", "chunked");
}

bool HttpResponseHeaders::IsCookieResponseHeader(std::string_view name) {
  return response_headers_rust::cookie_response_header(Bytes(name));
}

void HttpResponseHeaders::WriteIntoTrace(perfetto::TracedValue context) const {
  perfetto::TracedDictionary dict = std::move(context).WriteDictionary();
  dict.Add("response_code", response_code_);

  auto headers = dict.AddArray("headers");
  for (const auto& parsed : parsed_) {
    auto header = headers.AppendDictionary();
    header.Add("name", header_name(parsed));
    header.Add("value", header_value(parsed));
  }
}

bool HttpResponseHeaders::StrictlyEquals(
    const HttpResponseHeaders& other) const {
  // This is used only for unit testing this class, so while the `raw_headers_`
  // values being equal should imply that `parsed_` are equal as well, assuming
  // there are no bugs, this method exists in part to detect for such bugs.
  return http_version_ == other.http_version_ &&
         response_code_ == other.response_code_ &&
         raw_headers_ == other.raw_headers_ &&
         response_headers_rust::same_headers(Fields(parsed_),
                                             Fields(other.parsed_));
}

}  // namespace net
