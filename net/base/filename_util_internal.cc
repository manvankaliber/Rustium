// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/base/filename_util_internal.h"

#include <algorithm>
#include <cstdint>
#include <utility>
#include <vector>

#include "base/check.h"
#include "base/containers/span.h"
#include "base/containers/span_rust.h"
#include "base/files/file_path.h"
#include "base/files/file_util.h"
#include "base/strings/escape.h"
#include "base/strings/string_util.h"
#include "base/strings/sys_string_conversions.h"
#include "base/strings/utf_string_conversions.h"
#include "build/build_config.h"
#include "net/base/filename_policy.rs.h"
#include "net/base/filename_util.h"
#include "net/base/mime_util.h"
#include "net/base/net_string_util.h"
#include "net/http/http_content_disposition.h"
#include "url/gurl.h"

namespace net {
namespace {

using NativeString = base::FilePath::StringType;
using NativeView = base::FilePath::StringViewType;

constexpr bool kWindows = BUILDFLAG(IS_WIN);
static_assert(sizeof(base::FilePath::CharType) == (kWindows ? 2 : 1));

rust::Slice<const uint8_t> NativeBytes(NativeView value) {
  return base::SpanToRustSlice(base::as_byte_span(value));
}

void Sanitize(NativeString* filename,
              bool replace_trailing,
              bool require_usable) {
  auto bytes = base::as_writable_byte_span(*filename);
  const size_t length = filename_policy::sanitize(
      rust::Slice<uint8_t>(bytes.data(), bytes.size()), kWindows,
      replace_trailing, require_usable);
  filename->resize(length);
}

void StripExtensionSeparator(NativeString& extension) {
  if (!extension.empty()) {
    extension.erase(extension.begin());
  }
}

// Keep Chromium's escape handling and native charset fallback.
std::string DecodeUrlFilename(const GURL& url,
                              const std::string& referrer_charset) {
  std::string filename = base::UnescapeBinaryURLComponent(
      url.ExtractFileName(), base::UnescapeRule::NORMAL);
  if (base::IsStringUTF8(filename)) {
    return filename;
  }
  std::u16string utf16;
  if (!referrer_charset.empty() &&
      ConvertToUTF16(filename, referrer_charset.c_str(), &utf16)) {
    return base::UTF16ToUTF8(utf16);
  }
  return base::WideToUTF8(base::SysNativeMBToWide(filename));
}

}  // namespace

void SanitizeGeneratedFileName(NativeString* filename, bool replace_trailing) {
  Sanitize(filename, replace_trailing, /*require_usable=*/false);
}

bool IsShellIntegratedExtension(const NativeString& extension) {
  // LINT.IfChange(ShellIntegratedExtensions)
  return filename_policy::is_shell_integrated(NativeBytes(extension), kWindows);
  // LINT.ThenChange(//content/browser/file_system_access/file_system_chooser.cc:ShellIntegratedExtensions)
}

void EnsureSafeExtension(const std::string& mime_type,
                         bool ignore_extension,
                         base::FilePath* file_name) {
  DCHECK(file_name);
  NativeString extension = file_name->Extension();
  StripExtensionSeparator(extension);
  NativeString preferred;
  if (filename_policy::should_lookup_mime(mime_type.empty(), extension.empty(),
                                          ignore_extension) &&
      GetPreferredExtensionForMimeType(mime_type, &preferred)) {
    std::vector<NativeString> extensions;
    GetExtensionsForMimeType(mime_type, &extensions);
    // The extensions vector owns the path units throughout the call.
    std::vector<filename_policy::MimeExtension> mime_extensions;
    mime_extensions.reserve(extensions.size());
    for (const NativeString& item : extensions) {
      mime_extensions.push_back({NativeBytes(item)});
    }
    NativeString final_extension = file_name->FinalExtension();
    StripExtensionSeparator(final_extension);
    if (!filename_policy::matches_mime_extension(
            NativeBytes(extension), NativeBytes(final_extension),
            rust::Slice<const filename_policy::MimeExtension>(
                mime_extensions))) {
      extension = std::move(preferred);
    }
  }

#if BUILDFLAG(IS_WIN)
  if (IsShellIntegratedExtension(extension)) {
    extension = FILE_PATH_LITERAL("download");
  }
#endif

  *file_name = file_name->ReplaceExtension(extension);
}

void GenerateSafeFileName(const std::string& mime_type,
                          bool ignore_extension,
                          base::FilePath* file_path) {
  EnsureSafeExtension(mime_type, ignore_extension, file_path);

#if BUILDFLAG(IS_WIN)
  NativeString leaf_name = file_path->BaseName().value();
  DCHECK(!leaf_name.empty());
  if (base::IsReservedNameOnWindows(leaf_name)) {
    const auto prefixed =
        filename_policy::prefix_reserved_name(NativeBytes(leaf_name));
    leaf_name.resize(prefixed.size() / sizeof(base::FilePath::CharType));
    auto bytes = base::as_writable_byte_span(leaf_name);
    std::copy(prefixed.begin(), prefixed.end(), bytes.begin());
    *file_path = file_path->DirName();
    if (file_path->value() == base::FilePath::kCurrentDirectory) {
      *file_path = base::FilePath(leaf_name);
    } else {
      *file_path = file_path->Append(leaf_name);
    }
  }
#endif
}

bool FilePathToString16(const base::FilePath& path, std::u16string* converted) {
#if BUILDFLAG(IS_WIN)
  converted->assign(path.value().begin(), path.value().end());
  return true;
#elif BUILDFLAG(IS_POSIX)
  std::string component8 = path.AsUTF8Unsafe();
  return !component8.empty() &&
         base::UTF8ToUTF16(component8.c_str(), component8.size(), converted);
#endif
}

std::u16string GetSuggestedFilenameImpl(
    const GURL& url,
    const std::string& content_disposition,
    const std::string& referrer_charset,
    const std::string& suggested_name,
    const std::string& mime_type,
    const std::string& default_name,
    bool should_replace_extension,
    ReplaceIllegalCharactersFunction replace_illegal_characters_function) {
  // Callers can supply a localized fallback in default_name.
  static constexpr auto kFinalFallbackName = FILE_PATH_LITERAL("download");
  std::string filename;
  if (!content_disposition.empty()) {
    filename = HttpContentDisposition(content_disposition, referrer_charset)
                   .filename();
  }

  const auto plan = filename_policy::choose_filename(
      filename.empty(), suggested_name.empty(), default_name.empty(),
      url.is_valid(), url.SchemeIs("about") || url.SchemeIs("data"));
  using filename_policy::FilenameSource;
  bool url_filename_has_query = false;
  switch (plan.source) {
    case FilenameSource::ContentDisposition:
      break;
    case FilenameSource::Suggested:
      filename = suggested_name;
      break;
    case FilenameSource::Url:
      filename = DecodeUrlFilename(url, referrer_charset);
      url_filename_has_query = !filename.empty() && url.has_query();
      break;
    case FilenameSource::None:
      break;
  }
  if (filename.empty() && plan.allow_host_fallback) {
    filename = url.GetHost();
  }

#if BUILDFLAG(IS_WIN)
  NativeString result_str = base::UTF8ToWide(filename);
  const NativeString default_name_str = base::UTF8ToWide(default_name);
#elif BUILDFLAG(IS_POSIX)
  NativeString result_str = filename;
  const NativeString& default_name_str = default_name;
#else
#error Unsupported platform
#endif
  Sanitize(&result_str, kWindows, /*require_usable=*/true);
  const bool used_fallback = result_str.empty();
  if (used_fallback) {
    result_str =
        default_name_str.empty() ? kFinalFallbackName : default_name_str;
  }

  replace_illegal_characters_function(&result_str, '_');
  base::FilePath result(result_str);
  const auto extension_policy = filename_policy::suggested_extension_policy(
      plan.source, url_filename_has_query, used_fallback,
      should_replace_extension);
  GenerateSafeFileName(
      extension_policy.use_mime_type ? mime_type : std::string(),
      extension_policy.overwrite, &result);

  std::u16string result16;
  if (!FilePathToString16(result, &result16)) {
    result = base::FilePath(default_name_str);
    if (!FilePathToString16(result, &result16)) {
      result = base::FilePath(kFinalFallbackName);
      FilePathToString16(result, &result16);
    }
  }
  return result16;
}

base::FilePath GenerateFileNameImpl(
    const GURL& url,
    const std::string& content_disposition,
    const std::string& referrer_charset,
    const std::string& suggested_name,
    const std::string& mime_type,
    const std::string& default_file_name,
    bool should_replace_extension,
    ReplaceIllegalCharactersFunction replace_illegal_characters_function) {
  std::u16string file_name = GetSuggestedFilenameImpl(
      url, content_disposition, referrer_charset, suggested_name, mime_type,
      default_file_name, should_replace_extension,
      replace_illegal_characters_function);

#if BUILDFLAG(IS_WIN)
  base::FilePath generated_name(base::AsWStringView(file_name));
#elif BUILDFLAG(IS_POSIX)
  base::FilePath generated_name(
      base::SysWideToNativeMB(base::UTF16ToWide(file_name)));
#endif

  DCHECK(!generated_name.empty());

  return generated_name;
}

}  // namespace net
