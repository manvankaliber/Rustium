// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/base/url_util.h"

#include "build/build_config.h"
#include "url/url_canon_stdstring.h"

#if BUILDFLAG(IS_POSIX)
#include <netinet/in.h>
#elif BUILDFLAG(IS_WIN)
#include <ws2tcpip.h>
#endif

#include <cstdint>
#include <optional>
#include <string_view>

#include "base/check_op.h"
#include "base/compiler_specific.h"
#include "base/containers/span_rust.h"
#include "base/strings/escape.h"
#include "base/strings/utf_string_conversions.h"
#include "net/base/host_port_rust_ffi.h"
#include "net/base/ip_address.h"
#include "net/base/registry_controlled_domains/registry_controlled_domain.h"
#include "net/base/schemeful_site.h"
#include "net/base/url_policy.rs.h"
#include "url/gurl.h"
#include "url/origin.h"
#include "url/scheme_host_port.h"
#include "url/url_canon.h"
#include "url/url_canon_internal.h"
#include "url/url_canon_ip.h"
#include "url/url_constants.h"
#include "url/url_util.h"

namespace net {

namespace {

rust::Slice<const uint8_t> Bytes(std::string_view input) {
  return base::SpanToRustSlice(base::as_byte_span(input));
}

std::string_view StringView(const rust::Vec<uint8_t>& bytes) {
  if (bytes.empty()) {
    // GURL distinguishes an empty replacement from no replacement.
    return "";
  }
  // SAFETY: The Rust vector holds size() initialized bytes and outlives the
  // returned view.
  return UNSAFE_BUFFERS(std::string_view(
      reinterpret_cast<const char*>(bytes.data()), bytes.size()));
}

std::string UnescapeQueryValue(std::string_view value) {
  return base::UnescapeURLComponent(
      value, base::UnescapeRule::SPACES | base::UnescapeRule::PATH_SEPARATORS |
                 base::UnescapeRule::URL_SPECIAL_CHARS_EXCEPT_PATH_SEPARATORS |
                 base::UnescapeRule::REPLACE_PLUS_WITH_SPACE);
}

// Helper function used by GetIdentityFromURL. If |escaped_text| can be "safely
// unescaped" to a valid UTF-8 string, return that string, as UTF-16. Otherwise,
// convert it as-is to UTF-16. "Safely unescaped" is defined as having no
// escaped character between '0x00' and '0x1F', inclusive.
std::u16string UnescapeIdentityString(std::string_view escaped_text) {
  std::string unescaped_text;
  if (base::UnescapeBinaryURLComponentSafe(
          escaped_text, false /* fail_on_path_separators */, &unescaped_text)) {
    std::u16string result;
    if (base::UTF8ToUTF16(unescaped_text.data(), unescaped_text.length(),
                          &result)) {
      return result;
    }
  }
  return base::UTF8ToUTF16(escaped_text);
}

}  // namespace

GURL AppendQueryParameter(const GURL& url,
                          std::string_view name,
                          std::string_view value) {
  const std::string escaped_name = base::EscapeQueryParamValue(name, true);
  const std::string escaped_value = base::EscapeQueryParamValue(value, true);
  const auto query = url_policy::append_query_parameter(
      Bytes(url.query()), Bytes(escaped_name), Bytes(escaped_value));
  GURL::Replacements replacements;
  replacements.SetQueryStr(StringView(query));
  return url.ReplaceComponents(replacements);
}

GURL AppendOrReplaceQueryParameter(const GURL& url,
                                   std::string_view name,
                                   std::optional<std::string_view> value) {
  const std::string escaped_name = base::EscapeQueryParamValue(name, true);
  const std::string escaped_value =
      value ? base::EscapeQueryParamValue(*value, true) : std::string();
  const auto query = url_policy::replace_query_parameter(
      Bytes(url.query()), Bytes(escaped_name), Bytes(escaped_value),
      value.has_value());
  GURL::Replacements replacements;
  replacements.SetQueryStr(StringView(query));
  return url.ReplaceComponents(replacements);
}

GURL AppendOrReplaceRef(const GURL& url, const std::string_view& ref) {
  GURL::Replacements replacements;
  replacements.SetRefStr(ref);
  return url.ReplaceComponents(replacements);
}

QueryIterator::QueryIterator(const GURL& url)
    : url_(url), at_end_(!url.is_valid()) {
  if (!at_end_) {
    query_ = url.parsed_for_possibly_invalid_spec().query;
    Advance();
  }
}

QueryIterator::~QueryIterator() = default;

std::string_view QueryIterator::GetKey() const {
  DCHECK(!at_end_);
  if (key_.is_nonempty()) {
    return std::string_view(url_->spec()).substr(key_.begin, key_.len);
  }
  return std::string_view();
}

std::string_view QueryIterator::GetValue() const {
  DCHECK(!at_end_);
  if (value_.is_nonempty()) {
    return std::string_view(url_->spec()).substr(value_.begin, value_.len);
  }
  return std::string_view();
}

const std::string& QueryIterator::GetUnescapedValue() {
  DCHECK(!at_end_);
  if (value_.is_nonempty() && unescaped_value_.empty()) {
    unescaped_value_ = UnescapeQueryValue(GetValue());
  }
  return unescaped_value_;
}

bool QueryIterator::IsAtEnd() const {
  return at_end_;
}

void QueryIterator::Advance() {
  DCHECK(!at_end_);
  key_.reset();
  value_.reset();
  unescaped_value_.clear();
  at_end_ = !query_.is_nonempty();
  if (at_end_) {
    return;
  }
  const auto pair =
      url_policy::next_query_pair(Bytes(query_.AsViewOn(url_->spec())));
  key_ = url::Component(query_.begin, static_cast<int>(pair.key_len));
  value_ = url::Component(query_.begin + static_cast<int>(pair.value_begin),
                          static_cast<int>(pair.value_len));
  query_.begin += static_cast<int>(pair.consumed);
  query_.len -= static_cast<int>(pair.consumed);
}

bool GetValueForKeyInQuery(const GURL& url,
                           std::string_view search_key,
                           std::string* out_value) {
  if (!url.is_valid()) {
    return false;
  }
  const std::string_view query = url.query();
  const auto match =
      url_policy::find_query_value(Bytes(query), Bytes(search_key));
  if (match.found && out_value) {
    *out_value = match.len == 0
                     ? std::string()
                     : UnescapeQueryValue(query.substr(match.begin, match.len));
  }
  return match.found;
}

bool ParseHostAndPort(std::string_view input, std::string* host, int* port) {
  return host_port_rust::ParseHostAndPort(input, host, port);
}

std::string GetHostAndPort(const GURL& url) {
  return std::string(StringView(url_policy::format_host_and_port(
      Bytes(url.host()), url.EffectiveIntPort())));
}

std::string GetHostAndOptionalPort(const GURL& url) {
  if (url.has_port()) {
    return std::string(StringView(url_policy::format_host_and_text_port(
        Bytes(url.host()), Bytes(url.port()))));
  }
  return url.GetHost();
}

NET_EXPORT std::string GetHostAndOptionalPort(
    const url::SchemeHostPort& scheme_host_port) {
  int default_port = url::DefaultPortForScheme(scheme_host_port.scheme());
  if (default_port != scheme_host_port.port()) {
    return std::string(StringView(url_policy::format_host_and_port(
        Bytes(scheme_host_port.host()), scheme_host_port.port())));
  }
  return scheme_host_port.host();
}

std::string TrimEndingDot(std::string_view host) {
  return std::string(host.substr(0, url_policy::trimmed_host_len(Bytes(host))));
}

std::string GetHostOrSpecFromURL(const GURL& url) {
  return url.has_host() ? TrimEndingDot(url.host()) : url.spec();
}

std::string GetSuperdomain(std::string_view domain) {
  return std::string(
      domain.substr(url_policy::superdomain_begin(Bytes(domain))));
}

bool IsSubdomainOf(std::string_view subdomain, std::string_view superdomain) {
  return url_policy::is_subdomain_of(Bytes(subdomain), Bytes(superdomain));
}

namespace {
std::string CanonicalizeHost(std::string_view host,
                             bool is_file_scheme,
                             url::CanonHostInfo* host_info) {
  // Try to canonicalize the host.
  const url::Component raw_host_component(0, static_cast<int>(host.length()));
  std::string canon_host;
  url::StdStringCanonOutput canon_host_output(&canon_host);
  // A url::StdStringCanonOutput starts off with a zero length buffer. The
  // first time through Grow() immediately resizes it to 32 bytes, incurring
  // a malloc. With libcxx a 22 byte or smaller request can be accommodated
  // within the std::string itself (i.e. no malloc occurs). Start the buffer
  // off at the max size to avoid a malloc on short strings.
  // NOTE: To ensure the final size is correctly reflected, it's necessary
  // to call Complete() which will adjust the size to the actual bytes written.
  // This is handled below for success cases, while failure cases discard all
  // the output.
  const int kCxxMaxStringBufferSizeWithoutMalloc = 22;
  canon_host_output.Resize(kCxxMaxStringBufferSizeWithoutMalloc);
  if (is_file_scheme) {
    url::CanonicalizeFileHostVerbose(host, raw_host_component,
                                     canon_host_output, *host_info);
  } else {
    url::CanonicalizeSpecialHostVerbose(host, raw_host_component,
                                        canon_host_output, *host_info);
  }

  if (host_info->out_host.is_nonempty() &&
      host_info->family != url::CanonHostInfo::BROKEN) {
    // Success!  Assert that there's no extra garbage.
    canon_host_output.Complete();
    DCHECK_EQ(host_info->out_host.len, static_cast<int>(canon_host.length()));
  } else {
    // Empty host, or canonicalization failed.  We'll return empty.
    canon_host.clear();
  }

  return canon_host;
}
}  // namespace

std::string CanonicalizeHostSupportsBareIPV6(std::string_view host,
                                             url::CanonHostInfo* host_info) {
  const auto bracketed_host = url_policy::bracket_host_with_colon(Bytes(host));
  return CanonicalizeHost(
      bracketed_host.empty() ? host : StringView(bracketed_host), host_info);
}

std::string CanonicalizeHost(std::string_view host,
                             url::CanonHostInfo* host_info) {
  return CanonicalizeHost(host, /*is_file_scheme=*/false, host_info);
}

std::string CanonicalizeFileHost(std::string_view host,
                                 url::CanonHostInfo* host_info) {
  return CanonicalizeHost(host, /*is_file_scheme=*/true, host_info);
}

bool IsCanonicalizedHostCompliant(std::string_view host) {
  return url_policy::is_canonicalized_host_compliant(Bytes(host));
}

bool IsHostnameNonUnique(std::string_view hostname) {
  url::CanonHostInfo host_info;
  std::string canonical_name =
      CanonicalizeHostSupportsBareIPV6(hostname, &host_info);

  // If canonicalization fails, then the input is truly malformed. However,
  // to avoid mis-reporting bad inputs as "non-unique", treat them as unique.
  if (canonical_name.empty()) {
    return false;
  }

  // If |hostname| is an IP address, check to see if it's in an IANA-reserved
  // range reserved for non-publicly routable networks.
  if (host_info.IsIPAddress()) {
    IPAddress host_addr;
    if (!host_addr.AssignFromIPLiteral(hostname.substr(
            host_info.out_host.begin, host_info.out_host.len))) {
      return false;
    }
    switch (host_info.family) {
      case url::CanonHostInfo::IPV4:
      case url::CanonHostInfo::IPV6:
        return !host_addr.IsPubliclyRoutable();
      case url::CanonHostInfo::NEUTRAL:
      case url::CanonHostInfo::BROKEN:
        return false;
    }
  }

  // Check for a registry controlled portion of |hostname|, ignoring private
  // registries, as they already chain to ICANN-administered registries,
  // and explicitly ignoring unknown registries. Registry identifiers themselves
  // are also treated as unique, since a TLD is a valid hostname and can host a
  // web server.
  //
  // Note: This means that as new gTLDs are introduced on the Internet, they
  // will be treated as non-unique until the registry controlled domain list
  // is updated. However, because gTLDs are expected to provide significant
  // advance notice to deprecate older versions of this code, this an
  // acceptable tradeoff.
  return !registry_controlled_domains::HostHasRegistryControlledDomain(
             canonical_name,
             registry_controlled_domains::EXCLUDE_UNKNOWN_REGISTRIES,
             registry_controlled_domains::EXCLUDE_PRIVATE_REGISTRIES) &&
         !registry_controlled_domains::HostIsRegistryIdentifier(
             canonical_name,
             registry_controlled_domains::EXCLUDE_PRIVATE_REGISTRIES);
}

bool IsLocalhost(const GURL& url) {
  return HostStringIsLocalhost(url.HostNoBracketsPiece());
}

bool HostStringIsLocalhost(std::string_view host) {
  IPAddress ip_address;
  if (ip_address.AssignFromIPLiteral(host)) {
    return ip_address.IsLoopback();
  }
  return IsLocalHostname(host);
}

GURL SimplifyUrlForRequest(const GURL& url) {
  DCHECK(url.is_valid());
  // Fast path to avoid re-canonicalization via ReplaceComponents.
  if (!url.has_username() && !url.has_password() && !url.has_ref()) {
    return url;
  }
  GURL::Replacements replacements;
  replacements.ClearUsername();
  replacements.ClearPassword();
  replacements.ClearRef();
  return url.ReplaceComponents(replacements);
}

GURL RemoveCredentialsFromUrl(const GURL& url) {
  DCHECK(url.is_valid());
  // Fast path to avoid re-canonicalization via ReplaceComponents.
  if (!url.has_username() && !url.has_password()) {
    return url;
  }
  GURL::Replacements replacements;
  replacements.ClearUsername();
  replacements.ClearPassword();
  return url.ReplaceComponents(replacements);
}

GURL ChangeWebSocketSchemeToHttpScheme(const GURL& url) {
  DCHECK(url.SchemeIsWSOrWSS());
  GURL::Replacements replace_scheme;
  replace_scheme.SetSchemeStr(url.SchemeIs(url::kWssScheme) ? url::kHttpsScheme
                                                            : url::kHttpScheme);
  return url.ReplaceComponents(replace_scheme);
}

bool IsStandardSchemeWithNetworkHost(std::string_view scheme) {
  // file scheme is special. Windows file share origins can have network hosts.
  if (scheme == url::kFileScheme) {
    return true;
  }

  url::SchemeType scheme_type;
  if (!url::GetStandardSchemeType(scheme, &scheme_type)) {
    return false;
  }
  return scheme_type == url::SCHEME_WITH_HOST_PORT_AND_USER_INFORMATION ||
         scheme_type == url::SCHEME_WITH_HOST_AND_PORT;
}

OriginRelation GetOriginRelation(const url::Origin& target_origin,
                                 const url::Origin& related_origin) {
  if (target_origin == related_origin) {
    return OriginRelation::kSameOrigin;
  }

  return SchemefulSite::IsSameSite(target_origin, related_origin)
             ? OriginRelation::kSameSite
             : OriginRelation::kCrossSite;
}

OriginRelation GetOriginRelation(const GURL& target_url,
                                 const url::Origin& related_origin) {
  return GetOriginRelation(url::Origin::Create(target_url), related_origin);
}

void GetIdentityFromURL(const GURL& url,
                        std::u16string* username,
                        std::u16string* password) {
  *username = UnescapeIdentityString(url.GetUsername());
  *password = UnescapeIdentityString(url.GetPassword());
}

bool HasGoogleHost(const GURL& url) {
  return IsGoogleHost(url.host());
}

bool IsGoogleHost(std::string_view host) {
  return url_policy::is_google_host(Bytes(host));
}

bool IsGoogleHostWithAlpnH3(std::string_view host) {
  return url_policy::is_google_host_with_alpn_h3(Bytes(host));
}

bool IsLocalHostname(std::string_view host) {
  return url_policy::is_local_hostname(Bytes(host));
}

std::string UnescapePercentEncodedUrl(std::string_view input) {
  const auto form_bytes = url_policy::replace_form_pluses(Bytes(input));
  return url::DecodeUrlEscapeSequences(StringView(form_bytes),
                                       url::DecodeUrlMode::kUtf8);
}

}  // namespace net
