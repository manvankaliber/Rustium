// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/base/mime_util.h"

#include <algorithm>
#include <array>
#include <cstdint>
#include <optional>
#include <string>
#include <string_view>
#include <unordered_set>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/dcheck_is_on.h"
#include "base/no_destructor.h"
#include "base/rand_util.h"
#include "base/strings/strcat.h"
#include "base/strings/string_view_util.h"
#include "base/strings/utf_string_conversions.h"
#include "build/build_config.h"
#include "net/base/mime_policy.rs.h"
#include "net/base/mime_type_rust_adapter.h"
#include "net/base/platform_mime_util.h"

namespace net {
namespace {

using mime_type_internal::Bytes;

std::string_view View(rust::Str text) {
  return std::string_view(text);
}

std::string& GetOverridingMimeType() {
  static base::NoDestructor<std::string> overriding_mime_type;
  return *overriding_mime_type;
}

base::FilePath::StringType FilePathString(std::string_view text) {
#if BUILDFLAG(IS_WIN)
  return base::UTF8ToWide(text);
#else
  return std::string(text);
#endif
}

class MimeUtil : public PlatformMimeUtil {
 public:
  static const MimeUtil& Get() {
    static const base::NoDestructor<MimeUtil> instance;
    return *instance;
  }

  bool LookupExtension(const base::FilePath::StringType& ext,
                       bool include_platform_types,
                       std::string* result) const {
    DCHECK(ext.empty() || ext[0] != '.')
        << "extension passed in must not include leading dot";
    if (!GetOverridingMimeType().empty()) {
      *result = GetOverridingMimeType();
      return true;
    }

    if (!mime_policy::valid_extension(
            base::SpanToRustSlice(base::as_byte_span(ext)),
            sizeof(base::FilePath::CharType))) {
      return false;
    }

    // Only the built-in tables use the UTF-8 conversion. The platform sees
    // the original native extension, with its case and any leading dots.
    const std::string narrow = base::FilePath(ext).AsUTF8Unsafe();
    const auto primary = mime_policy::mime_for_extension(Bytes(narrow), false);
    if (!primary.empty()) {
      *result = View(primary);
      return true;
    }
    if (include_platform_types &&
        GetPlatformMimeTypeFromExtension(ext, result)) {
      return true;
    }
    const auto secondary = mime_policy::mime_for_extension(Bytes(narrow), true);
    if (secondary.empty()) {
      return false;
    }
    *result = View(secondary);
    return true;
  }

  bool PreferredExtension(std::string_view mime_type,
                          base::FilePath::StringType* extension) const {
    if (GetPlatformPreferredExtensionForMimeType(mime_type, extension)) {
      return true;
    }
    const auto preferred = mime_policy::preferred_extension(Bytes(mime_type));
    if (preferred.empty()) {
      return false;
    }
    *extension = FilePathString(View(preferred));
    return true;
  }
};

bool LookupFile(const base::FilePath& path,
                bool include_platform_types,
                std::string* result) {
  const auto extension = path.Extension();
  return !extension.empty() &&
         MimeUtil::Get().LookupExtension(extension.substr(1),
                                         include_platform_types, result);
}

#if DCHECK_IS_ON()
std::vector<mime_policy::Parameter> BorrowParameters(
    const base::StringPairs& parameters) {
  std::vector<mime_policy::Parameter> borrowed;
  borrowed.reserve(parameters.size());
  for (const auto& [name, value] : parameters) {
    borrowed.push_back({Bytes(name), Bytes(value)});
  }
  return borrowed;
}
#endif

// The Rust plan supplies ordered fragments and append stages. Borrow native
// strings at each stage, since an input can be the destination itself.
void AppendMultipartStage(rust::Slice<const mime_policy::MultipartPiece> pieces,
                          const std::array<const std::string*, 5>& inputs,
                          std::string* post_data) {
  std::array<std::string_view, 7> views;
  base::span<std::string_view> unused(views);
  for (const auto& piece : pieces) {
    unused.front() = piece.source == 0
                         ? View(piece.literal)
                         : std::string_view(*inputs.at(piece.source - 1));
    unused = unused.subspan(1);
  }
  base::StrAppend(post_data, base::span(views).first(pieces.size()));
}

void AppendMultipart(const std::string& name,
                     const std::string* file_name,
                     const std::string& value,
                     const std::string& boundary,
                     const std::string& content_type,
                     std::string* post_data) {
  DCHECK(post_data);
  const auto plan = mime_policy::multipart_part(
      file_name != nullptr,
      !content_type.empty() || &content_type == post_data);
  const std::array inputs = {&boundary, &name, file_name, &content_type,
                             &value};
  AppendMultipartStage(plan.disposition, inputs, post_data);
  if (!plan.content_type.empty()) {
    AppendMultipartStage(plan.content_type, inputs, post_data);
  }
  AppendMultipartStage(plan.value, inputs, post_data);
}

}  // namespace

bool GetMimeTypeFromExtension(const base::FilePath::StringType& ext,
                              std::string* mime_type) {
  return MimeUtil::Get().LookupExtension(ext, true, mime_type);
}

bool GetWellKnownMimeTypeFromExtension(const base::FilePath::StringType& ext,
                                       std::string* mime_type) {
  return MimeUtil::Get().LookupExtension(ext, false, mime_type);
}

bool GetMimeTypeFromFile(const base::FilePath& file_path,
                         std::string* mime_type) {
  return LookupFile(file_path, true, mime_type);
}

bool GetWellKnownMimeTypeFromFile(const base::FilePath& file_path,
                                  std::string* mime_type) {
  return LookupFile(file_path, false, mime_type);
}

bool GetPreferredExtensionForMimeType(std::string_view mime_type,
                                      base::FilePath::StringType* extension) {
  return MimeUtil::Get().PreferredExtension(mime_type, extension);
}

bool MatchesMimeType(std::string_view mime_type_pattern,
                     std::string_view mime_type,
                     MimeTypeValidationLevel validation_level) {
  const auto match = mime_policy::matches_mime_type(
      Bytes(mime_type_pattern), Bytes(mime_type),
      static_cast<int32_t>(validation_level), DCHECK_IS_ON());
#if DCHECK_IS_ON()
  if (match.pattern_parameters != 0) {
    // Keep diagnostics and their callbacks in the native splitting service.
    base::StringPairs pattern;
    base::StringPairs actual;
    base::SplitStringIntoKeyValuePairs(
        mime_type_pattern.substr(match.pattern_parameters), '=', ';', &pattern);
    base::SplitStringIntoKeyValuePairs(
        mime_type.substr(match.actual_parameters), '=', ';', &actual);
    const auto pattern_views = BorrowParameters(pattern);
    const auto actual_views = BorrowParameters(actual);
    return mime_policy::match_parameter_pairs(
        rust::Slice<const mime_policy::Parameter>(pattern_views),
        rust::Slice<const mime_policy::Parameter>(actual_views));
  }
#endif
  return match.matched;
}

bool ParseMimeType(std::string_view type_str,
                   std::string* mime_type,
                   base::StringPairs* params) {
  auto parsed = mime_type_internal::parse_mime(
      mime_type_internal::Bytes(type_str), params != nullptr);
  if (!parsed.valid) {
    return false;
  }
  // Materialize from input offsets before writes can invalidate an input view.
  std::string mime_value;
  if (mime_type) {
    mime_value =
        mime_type_internal::View(type_str, parsed.scratch, parsed.mime);
  }
  base::StringPairs parameters;
  if (params) {
    parameters.reserve(parsed.parameters.size());
    for (const auto& parameter : parsed.parameters) {
      parameters.emplace_back(
          mime_type_internal::View(type_str, parsed.scratch, parameter.name),
          mime_type_internal::View(type_str, parsed.scratch, parameter.value));
    }
  }
  if (mime_type) {
    *mime_type = std::move(mime_value);
  }
  if (params) {
    *params = std::move(parameters);
  }
  return true;
}

bool ParseMimeTypeWithoutParameter(std::string_view type_string,
                                   std::string* top_level_type,
                                   std::string* subtype) {
  const auto parsed = mime_type_internal::parse_without_parameters(
      mime_type_internal::Bytes(type_string));
  if (!parsed.valid) {
    return false;
  }
  std::string top_value;
  std::string sub_value;
  if (top_level_type) {
    top_value =
        type_string.substr(parsed.top.start, parsed.top.end - parsed.top.start);
  }
  if (subtype) {
    sub_value =
        type_string.substr(parsed.sub.start, parsed.sub.end - parsed.sub.start);
  }
  if (top_level_type) {
    *top_level_type = std::move(top_value);
  }
  if (subtype) {
    *subtype = std::move(sub_value);
  }
  return true;
}

bool IsValidTopLevelMimeType(std::string_view type_string) {
  return mime_policy::valid_top_level(Bytes(type_string));
}

void GetExtensionsForMimeType(
    std::string_view unsafe_mime_type,
    std::vector<base::FilePath::StringType>* extensions) {
  const auto query = mime_policy::extensions_for_mime(Bytes(unsafe_mime_type));
  if (query.skip) {
    return;
  }

  // Keep the native set and insertion order across platform and table entries.
  std::unordered_set<base::FilePath::StringType> unique_extensions;
  if (query.lookup_exact) {
    std::string lower(unsafe_mime_type);
    auto bytes = base::as_writable_byte_span(lower);
    mime_policy::lowercase_ascii(rust::Slice<uint8_t>(bytes));
    MimeUtil::Get().GetPlatformExtensionsForMimeType(lower, &unique_extensions);
  }
  for (const auto mime_type : query.platform_types) {
    MimeUtil::Get().GetPlatformExtensionsForMimeType(View(mime_type),
                                                     &unique_extensions);
  }
  for (const auto extension : query.table_extensions) {
    unique_extensions.insert(FilePathString(View(extension)));
  }
  extensions->resize(extensions->size() + unique_extensions.size());
  std::ranges::copy(
      unique_extensions,
      base::span(*extensions).last(unique_extensions.size()).begin());
}

NET_EXPORT std::string GenerateMimeMultipartBoundary() {
  const auto spec = mime_policy::multipart_boundary_spec();
  // RFC 1341 caps the complete boundary at 70 characters.
  std::array<uint8_t, 70> choices;
  auto random = base::span(choices).first(spec.random_count);
  for (uint8_t& choice : random) {
    choice = static_cast<uint8_t>(base::RandGenerator(spec.alphabet_size));
  }
  const auto boundary =
      mime_policy::multipart_boundary(base::SpanToRustSlice(random));
  return std::string(base::as_string_view(base::span(boundary.bytes)));
}

void AddMultipartValueForUpload(const std::string& value_name,
                                const std::string& value,
                                const std::string& mime_boundary,
                                const std::string& content_type,
                                std::string* post_data) {
  AppendMultipart(value_name, nullptr, value, mime_boundary, content_type,
                  post_data);
}

void AddMultipartValueForUploadWithFileName(const std::string& value_name,
                                            const std::string& file_name,
                                            const std::string& value,
                                            const std::string& mime_boundary,
                                            const std::string& content_type,
                                            std::string* post_data) {
  AppendMultipart(value_name, &file_name, value, mime_boundary, content_type,
                  post_data);
}

void AddMultipartFinalDelimiterForUpload(const std::string& mime_boundary,
                                         std::string* post_data) {
  DCHECK(post_data);
  AppendMultipartStage(mime_policy::multipart_final(),
                       {&mime_boundary, nullptr, nullptr, nullptr, nullptr},
                       post_data);
}

std::optional<std::string> ExtractMimeTypeFromMediaType(
    std::string_view type_string,
    bool accept_comma_separated) {
  const auto range = mime_policy::extract_media_type(Bytes(type_string),
                                                     accept_comma_separated);
  if (range.length == 0) {
    return std::nullopt;
  }
  return std::string(type_string.substr(range.start, range.length));
}

ScopedOverrideGetMimeTypeForTesting::ScopedOverrideGetMimeTypeForTesting(
    std::string_view overriding_mime_type) {
  GetOverridingMimeType() = overriding_mime_type;
}

ScopedOverrideGetMimeTypeForTesting::~ScopedOverrideGetMimeTypeForTesting() {
  GetOverridingMimeType().clear();
}

}  // namespace net
