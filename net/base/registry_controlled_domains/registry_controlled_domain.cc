// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// NB: Modelled after Mozilla's code (originally written by Pamela Greene,
// later modified by others), but almost entirely rewritten for Chrome.
//   (netwerk/dns/src/nsEffectiveTLDService.cpp)
/* ***** BEGIN LICENSE BLOCK *****
 * Version: MPL 1.1/GPL 2.0/LGPL 2.1
 *
 * The contents of this file are subject to the Mozilla Public License Version
 * 1.1 (the "License"); you may not use this file except in compliance with
 * the License. You may obtain a copy of the License at
 * http://www.mozilla.org/MPL/
 *
 * Software distributed under the License is distributed on an "AS IS" basis,
 * WITHOUT WARRANTY OF ANY KIND, either express or implied. See the License
 * for the specific language governing rights and limitations under the
 * License.
 *
 * The Original Code is Mozilla Effective-TLD Service
 *
 * The Initial Developer of the Original Code is
 * Google Inc.
 * Portions created by the Initial Developer are Copyright (C) 2006
 * the Initial Developer. All Rights Reserved.
 *
 * Contributor(s):
 *   Pamela Greene <pamg.bugs@gmail.com> (original author)
 *   Daniel Witte <dwitte@stanford.edu>
 *
 * Alternatively, the contents of this file may be used under the terms of
 * either the GNU General Public License Version 2 or later (the "GPL"), or
 * the GNU Lesser General Public License Version 2.1 or later (the "LGPL"),
 * in which case the provisions of the GPL or the LGPL are applicable instead
 * of those above. If you wish to allow use of your version of this file only
 * under the terms of either the GPL or the LGPL, and not to allow others to
 * use your version of this file under the terms of the MPL, indicate your
 * decision by deleting the provisions above and replace them with the notice
 * and other provisions required by the GPL or the LGPL. If you do not delete
 * the provisions above, a recipient may use your version of this file under
 * the terms of any one of the MPL, the GPL or the LGPL.
 *
 * ***** END LICENSE BLOCK ***** */

#include "net/base/registry_controlled_domains/registry_controlled_domain.h"

#include <array>
#include <cstdint>
#include <optional>
#include <ostream>
#include <string>
#include <string_view>
#include <vector>

#include "base/check_op.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/metrics/histogram_macros.h"
#include "base/no_destructor.h"
#include "base/notreached.h"
#include "base/numerics/safe_conversions.h"
#include "base/rand_util.h"
#include "base/strings/utf_string_conversions.h"
#include "base/synchronization/lock.h"
#include "base/types/expected_macros.h"
#include "base/types/is_instantiation.h"
#include "net/base/lookup_string_in_fixed_set.h"
#include "net/base/registry_controlled_domain_constants.h"
#include "net/base/registry_controlled_domains/effective_tld_names-reversed-inc.cc"
#include "net/base/registry_policy.rs.h"
#include "net/base/url_util.h"
#include "url/gurl.h"
#include "url/origin.h"
#include "url/third_party/mozilla/url_parse.h"
#include "url/url_canon_stdstring.h"
#include "url/url_util.h"

namespace net::registry_controlled_domains {

namespace {

// See make_dafsa.py for documentation of the generated dafsa byte array.
// This is mutable so that it can be overridden for testing.
base::span<const uint8_t> g_graph = kDafsa;

struct MappedHostComponent {
  size_t original_begin;
  size_t original_end;

  size_t canonical_begin;
  size_t canonical_end;

  // True if this component could be canonicalized.
  bool is_canonical;
};

// A thread-safe cache of the last `kMaxCacheSize` registry lookups. Implemented
// with a circular array but could just as easily be a base::LRUCache if you
// want LRU, with the additional overhead of the doubly-linked list pointers and
// seemingly negligible hit rate win. See crbug.com/383728878 for more
// information.
class RegistryLookupCache {
 public:
  constexpr static uint8_t kMaxCacheSize = 5;
  RegistryLookupCache() = default;
  ~RegistryLookupCache() = default;
  RegistryLookupCache(const RegistryLookupCache&) = delete;
  RegistryLookupCache& operator=(const RegistryLookupCache&) = delete;

  // The returned string_view is a reference to the incoming `host` and
  // therefore has the same lifetime.
  std::optional<std::string_view> Get(std::string_view host,
                                      PrivateRegistryFilter private_filter) {
    std::optional<std::string_view> result;

    {
      base::AutoLock scoped_lock(lock_);
      for (const CachedRegistryLookup& cached_result : cache_) {
        if (cached_result.host == host &&
            cached_result.private_filter == private_filter) {
          result = host.substr(cached_result.offset);
          break;
        }
      }
    }

    // This method is called frequently, so we only record a small fraction of
    // the results to avoid excessive overhead.
    if (base::ShouldRecordSubsampledMetric(0.00001)) {
      UMA_HISTOGRAM_BOOLEAN(
          "Net.RegistryControlledDomains.GetDomainAndRegistry.CacheHit.Sampled",
          result.has_value());
    }
    return result;
  }

  // Stores the input and output of a registry lookup. Rather than make a copy
  // of the output string, it stores the offset into the host string.
  void Set(std::string_view host,
           PrivateRegistryFilter private_filter,
           size_t offset) {
    base::AutoLock scoped_lock(lock_);
    DCHECK_GT(kMaxCacheSize, write_index_);
    cache_[write_index_] = CachedRegistryLookup(host, private_filter, offset);
    write_index_ = (write_index_ + 1) % kMaxCacheSize;
  }

 private:
  // Stores the input parameters and the output offset of a registry lookup.
  struct CachedRegistryLookup {
   public:
    CachedRegistryLookup() = default;
    CachedRegistryLookup(std::string_view host,
                         PrivateRegistryFilter private_filter,
                         size_t offset)
        : host(host),
          private_filter(private_filter),
          offset(base::checked_cast<uint32_t>(offset)) {}
    ~CachedRegistryLookup() = default;

    std::string host;
    PrivateRegistryFilter private_filter;
    uint32_t offset;
  };

  base::Lock lock_;
  std::array<CachedRegistryLookup, kMaxCacheSize> cache_ GUARDED_BY(lock_) = {};
  uint8_t write_index_ GUARDED_BY(lock_) = 0u;
};

// Used as the output of functions that calculate the registry in a hostname.
// `registry` is the substring of the host containing the registry identifier
// (or empty if none is found or the hostname is itself a registry identifier).
// `is_registry_identifier` is true if the host is itself a match for a registry
// identifier.
struct RegistryResult {
  std::string_view registry;
  bool is_registry_identifier = false;
};

rust::Slice<const uint8_t> HostBytes(std::string_view host) {
  return base::SpanToRustSlice(base::as_byte_span(host));
}

std::optional<RegistryResult> GetRegistryImpl(
    std::string_view host,
    UnknownRegistryFilter unknown_filter,
    PrivateRegistryFilter private_filter) {
  if (host.empty()) {
    return std::nullopt;
  }

  const auto trim = registry_policy::trim_host(HostBytes(host));
  if (trim.begin == trim.end) {
    return RegistryResult{"", false};
  }

  const std::string_view trimmed_host =
      host.substr(trim.begin, trim.end - trim.begin);
  const auto match = LookupSuffixInReversedSet(
      g_graph, private_filter == INCLUDE_PRIVATE_REGISTRIES, trimmed_host);
  const registry_policy::SuffixRule rule{
      .length = match ? match->suffix.size() : 0u,
      .wildcard = match && match->tags.Has(DomainRuleTag::kWildcard),
      .exception = match && match->tags.Has(DomainRuleTag::kException),
  };

  const auto boundary = registry_policy::registry_boundary(
      HostBytes(trimmed_host), host.size() - trim.end, rule,
      unknown_filter == INCLUDE_UNKNOWN_REGISTRIES);
  return RegistryResult{
      .registry = boundary.has_suffix ? host.substr(trim.begin + boundary.begin,
                                                    boundary.length)
                                      : std::string_view(""),
      .is_registry_identifier = boundary.is_registry_identifier,
  };
}

// DO NOT change the interface of this function without also updating the
// RegistryLookupCache.
std::string_view GetDomainAndRegistryImpl(
    std::string_view host,
    PrivateRegistryFilter private_filter) {
  CHECK(!host.empty());

  // Because this function is called frequently, and is quite expensive, we
  // 'memoize' previous instantiations of this function by using a cache. Since
  // this method can be called on dozens of sequences and threads, we make it
  // thread-safe.
  static base::NoDestructor<RegistryLookupCache> cache;

  // Check for the origin in the cache.
  std::optional<std::string_view> cached_result =
      cache->Get(host, private_filter);
  if (cached_result.has_value()) {
    return *cached_result;
  }

  // Find the registry for this host.
  const size_t registry_length =
      GetRegistryImpl(host, INCLUDE_UNKNOWN_REGISTRIES, private_filter)
          // Safe because the host is non-empty.
          .value()
          .registry.size();
  if (registry_length == 0) {
    return std::string_view();  // No registry.
  }
  const size_t offset =
      registry_policy::domain_start(HostBytes(host), registry_length);
  cache->Set(host, private_filter, offset);
  return host.substr(offset);
}

// Same as GetDomainAndRegistry, but returns the domain and registry as a
// std::string_view that references the underlying string of the passed-in
// |gurl|.
// TODO(pkalinnikov): Eliminate this helper by exposing std::string_view as the
// interface type for all the APIs.
std::string_view GetDomainAndRegistryAsStringPiece(
    std::string_view host,
    PrivateRegistryFilter filter) {
  if (host.empty() || url::HostIsIPAddress(host)) {
    return std::string_view();
  }
  return GetDomainAndRegistryImpl(host, filter);
}

// These two functions append the given string as-is to the given output,
// converting to UTF-8 if necessary.
void AppendInvalidString(std::string_view str, url::CanonOutput* output) {
  output->Append(str);
}
void AppendInvalidString(std::u16string_view str, url::CanonOutput* output) {
  output->Append(base::UTF16ToUTF8(str));
}

// Backend for PermissiveGetHostRegistry that handles both UTF-8 and UTF-16
// input.
template <typename T>
  requires base::is_instantiation<T, std::basic_string_view>
std::optional<T> DoPermissiveGetHostRegistry(
    T host,
    UnknownRegistryFilter unknown_filter,
    PrivateRegistryFilter private_filter) {
  std::string canonical_host;  // Do not modify outside of canon_output.
  canonical_host.reserve(host.length());
  url::StdStringCanonOutput canon_output(&canonical_host);

  std::vector<MappedHostComponent> components;

  for (size_t current = 0; current < host.length(); current++) {
    size_t begin = current;

    // Advance to next "." or end.
    current = host.find('.', begin);
    if (current == std::string::npos) {
      current = host.length();
    }

    MappedHostComponent mapping;
    mapping.original_begin = begin;
    mapping.original_end = current;
    mapping.canonical_begin = canon_output.length();
    mapping.is_canonical = true;

    // Try to append the canonicalized version of this component.
    T host_view = host.substr(begin, current - begin);
    if (!url::CanonicalizeHostSubstring(host_view, &canon_output)) {
      // Failed to canonicalize this component; append as-is.
      AppendInvalidString(host_view, &canon_output);
      mapping.is_canonical = false;
    }

    mapping.canonical_end = canon_output.length();
    components.push_back(mapping);

    if (current < host.length()) {
      canon_output.push_back('.');
    }
  }
  canon_output.Complete();

  ASSIGN_OR_RETURN(
      const std::string_view canonical_rcd,
      GetRegistryImpl(canonical_host, unknown_filter, private_filter)
          .transform(
              [](const RegistryResult& result) { return result.registry; }));
  if (canonical_rcd.empty()) {
    // No registry controlled domain.
    return T{};
  }

  // Find which host component the result started in.
  const size_t canonical_rcd_begin =
      canonical_host.length() - canonical_rcd.length();

  for (const auto& mapping : components) {
    // In the common case, GetRegistryImpl will identify the beginning
    // of a component and we can just return where that component was in the
    // original string.
    if (canonical_rcd_begin == mapping.canonical_begin) {
      return host.substr(mapping.original_begin);
    }

    if (canonical_rcd_begin >= mapping.canonical_end) {
      continue;
    }

    // Skip brute-force search if the component cannot be canonicalized.
    // In practice, we should only get here if mapping is the last item in
    // components. If the mapping cannot be canonicalized, RCD can only
    // fall into the middle of it if the mapping is the last in components,
    // such as "%EF%2E%FF%FE.er". In contrast, a hostname like
    // "%EF%2E%FF%FE.test.er" will hit one of the two canonical_rcd_begin checks
    // above because its RCD is "test.er" and the RCD doesn't fall in the middle
    // of a component.
    if (!mapping.is_canonical) {
      continue;
    }

    // The registry controlled domain begin was identified as being in the
    // middle of this dot-separated domain component in the non-canonical
    // input. This indicates some form of escaped dot, or a non-ASCII
    // character that was canonicalized to a dot.
    //
    // Brute-force search from the end by repeatedly canonicalizing longer
    // substrings until we get a match for the canonicalized version. This
    // can't be done with binary search because canonicalization might increase
    // or decrease the length of the produced string depending on where it's
    // split. This depends on the canonicalization process not changing the
    // order of the characters. Punycode can change the order of characters,
    // but it doesn't work across dots so this is safe.

    for (int current_try = static_cast<int>(mapping.original_end) - 1;
         current_try >= static_cast<int>(mapping.original_begin);
         current_try--) {
      std::string try_string;
      url::StdStringCanonOutput try_output(&try_string);

      if (!url::CanonicalizeHostSubstring(
              host.substr(current_try, mapping.original_end - current_try),
              &try_output)) {
        continue;  // Invalid substring, skip.
      }

      try_output.Complete();
      if (try_string == canonical_rcd) {
        return host.substr(current_try);
      }
    }
  }

  // We may get here if the host has components that can't be canonicalized.
  // This should only happen in fuzzing and tests, as invalid hostnames will get
  // blocked much earlier in the stack.
  return T{};
}

bool SameDomainOrHost(std::string_view host1,
                      std::string_view host2,
                      PrivateRegistryFilter filter) {
  switch (registry_policy::compare_hosts(HostBytes(host1), HostBytes(host2))) {
    case registry_policy::HostComparison::Different:
      return false;
    case registry_policy::HostComparison::Equal:
      return true;
    case registry_policy::HostComparison::CompareDomains:
      const std::string_view domain1 =
          GetDomainAndRegistryAsStringPiece(host1, filter);
      return !domain1.empty() &&
             registry_policy::same_domain(
                 HostBytes(domain1),
                 HostBytes(GetDomainAndRegistryAsStringPiece(host2, filter)));
  }
  NOTREACHED();
}

}  // namespace

std::string GetDomainAndRegistry(const GURL& gurl,
                                 PrivateRegistryFilter filter) {
  return std::string(GetDomainAndRegistryAsStringPiece(gurl.host(), filter));
}

std::string GetDomainAndRegistry(const url::Origin& origin,
                                 PrivateRegistryFilter filter) {
  return std::string(GetDomainAndRegistryAsStringPiece(origin.host(), filter));
}

std::string GetDomainAndRegistry(std::string_view host,
                                 PrivateRegistryFilter filter) {
  url::CanonHostInfo host_info;
  const std::string canon_host(CanonicalizeHost(host, &host_info));
  if (canon_host.empty() || host_info.IsIPAddress()) {
    return std::string();
  }
  return std::string(GetDomainAndRegistryImpl(canon_host, filter));
}

std::string_view GetDomainAndRegistryAsStringPiece(
    const url::Origin& origin,
    PrivateRegistryFilter filter) {
  return GetDomainAndRegistryAsStringPiece(origin.host(), filter);
}

bool SameDomainOrHost(const GURL& gurl1,
                      const GURL& gurl2,
                      PrivateRegistryFilter filter) {
  return SameDomainOrHost(gurl1.host(), gurl2.host(), filter);
}

bool SameDomainOrHost(const url::Origin& origin1,
                      const url::Origin& origin2,
                      PrivateRegistryFilter filter) {
  return SameDomainOrHost(origin1.host(), origin2.host(), filter);
}

bool SameDomainOrHost(const GURL& gurl,
                      const url::Origin& origin,
                      PrivateRegistryFilter filter) {
  return SameDomainOrHost(gurl.host(), origin.host(), filter);
}

std::optional<std::string_view> GetRegistry(
    const GURL& gurl,
    UnknownRegistryFilter unknown_filter,
    PrivateRegistryFilter private_filter) {
  std::string_view host = gurl.host();
  ASSIGN_OR_RETURN(RegistryResult result,
                   GetRegistryImpl(host, unknown_filter, private_filter));
  return result.registry;
}

bool HostHasRegistryControlledDomain(std::string_view host,
                                     UnknownRegistryFilter unknown_filter,
                                     PrivateRegistryFilter private_filter) {
  url::CanonHostInfo host_info;
  const std::string canon_host(CanonicalizeHost(host, &host_info));

  std::optional<std::string_view> rcd;
  switch (host_info.family) {
    case url::CanonHostInfo::IPV4:
    case url::CanonHostInfo::IPV6:
      // IP addresses don't have R.C.D.'s.
      return false;
    case url::CanonHostInfo::BROKEN:
      // Host is not canonicalizable. Fall back to the slower "permissive"
      // version.
      rcd = PermissiveGetHostRegistry(host, unknown_filter, private_filter);
      break;
    case url::CanonHostInfo::NEUTRAL:
      rcd = GetRegistryImpl(canon_host, unknown_filter, private_filter)
                .transform([](const RegistryResult& result) {
                  return result.registry;
                });
      break;
    default:
      NOTREACHED();
  }
  return rcd.has_value() && !rcd->empty();
}

bool HostIsRegistryIdentifier(std::string_view canon_host,
                              PrivateRegistryFilter private_filter) {
  // The input is expected to be a valid, canonicalized hostname (not an IP
  // address).
  CHECK(!canon_host.empty());
  url::CanonHostInfo host_info;
  std::string canonicalized = CanonicalizeHost(canon_host, &host_info);
  CHECK_EQ(canonicalized, canon_host);
  CHECK_EQ(host_info.family, url::CanonHostInfo::NEUTRAL);
  return GetRegistryImpl(canon_host, EXCLUDE_UNKNOWN_REGISTRIES, private_filter)
      // Safe because `canon_host` is non-empty.
      .value()
      .is_registry_identifier;
}

std::optional<std::string_view> GetCanonicalHostRegistry(
    std::string_view canon_host,
    UnknownRegistryFilter unknown_filter,
    PrivateRegistryFilter private_filter) {
#ifndef NDEBUG
  // Ensure passed-in host name is canonical.
  url::CanonHostInfo host_info;
  DCHECK_EQ(net::CanonicalizeHost(canon_host, &host_info), canon_host);
#endif

  ASSIGN_OR_RETURN(RegistryResult result,
                   GetRegistryImpl(canon_host, unknown_filter, private_filter));
  return result.registry;
}

std::optional<std::string_view> PermissiveGetHostRegistry(
    std::string_view host,
    UnknownRegistryFilter unknown_filter,
    PrivateRegistryFilter private_filter) {
  return DoPermissiveGetHostRegistry(host, unknown_filter, private_filter);
}

std::optional<std::u16string_view> PermissiveGetHostRegistry(
    std::u16string_view host,
    UnknownRegistryFilter unknown_filter,
    PrivateRegistryFilter private_filter) {
  return DoPermissiveGetHostRegistry(host, unknown_filter, private_filter);
}

void ResetFindDomainGraphForTesting() {
  g_graph = kDafsa;
}

void SetFindDomainGraphForTesting(base::span<const uint8_t> domains) {
  CHECK(!domains.empty());
  g_graph = domains;
}

}  // namespace net::registry_controlled_domains
