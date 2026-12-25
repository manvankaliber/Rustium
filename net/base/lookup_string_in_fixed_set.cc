// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/base/lookup_string_in_fixed_set.h"

#include <stddef.h>
#include <stdint.h>

#include <optional>
#include <string>
#include <string_view>
#include <vector>

#include "base/check.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "net/base/fixed_set.rs.h"
#include "net/base/registry_controlled_domain_constants.h"

namespace net {

std::optional<int> LookupStringInFixedSet(base::span<const uint8_t> graph,
                                          std::string_view key) {
  const int code =
      fixed_set::lookup(base::SpanToRustSlice(graph),
                        base::SpanToRustSlice(base::as_byte_span(key)));
  return code < 0 ? std::nullopt : std::optional<int>(code);
}

std::optional<SuffixMatch> LookupSuffixInReversedSet(
    base::span<const uint8_t> graph,
    bool include_private,
    std::string_view host) {
  constexpr uint8_t kPrivate =
      1u << static_cast<unsigned>(DomainRuleTag::kPrivate);
  const auto match =
      fixed_set::lookup_suffix(base::SpanToRustSlice(graph),
                               base::SpanToRustSlice(base::as_byte_span(host)),
                               include_private ? 0 : kPrivate);
  if (match.code < 0) {
    return std::nullopt;
  }
  return SuffixMatch{.tags = DomainRuleTags::FromEnumBitmask(match.code),
                     .suffix = host.substr(match.start)};
}

std::vector<std::string> EnumerateDafsaLanguageForTesting(
    base::span<const uint8_t> graph) {
  auto language = fixed_set::enumerate(base::SpanToRustSlice(graph));
  CHECK(language.complete) << "DAFSA includes a branch to nowhere";
  std::vector<std::string> entries;
  entries.reserve(language.entries.size());
  for (const auto& entry : language.entries) {
    entries.emplace_back(static_cast<std::string>(entry));
  }
  return entries;
}

}  // namespace net
