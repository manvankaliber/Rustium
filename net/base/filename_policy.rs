// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::filename_policy")]
mod ffi {
    enum FilenameSource {
        ContentDisposition,
        Suggested,
        Url,
        None,
    }

    struct FilenamePlan {
        source: FilenameSource,
        allow_host_fallback: bool,
    }

    struct ExtensionPolicy {
        use_mime_type: bool,
        overwrite: bool,
    }

    struct MimeExtension<'a> {
        value: &'a [u8],
    }

    extern "Rust" {
        fn choose_filename(
            content_disposition_empty: bool,
            suggested_empty: bool,
            default_empty: bool,
            url_valid: bool,
            url_has_no_filename: bool,
        ) -> FilenamePlan;
        fn suggested_extension_policy(
            source: FilenameSource,
            url_filename_has_query: bool,
            used_fallback: bool,
            force_overwrite: bool,
        ) -> ExtensionPolicy;
        fn sanitize(
            bytes: &mut [u8],
            windows: bool,
            replace_trailing: bool,
            require_usable: bool,
        ) -> usize;
        fn should_lookup_mime(mime_empty: bool, extension_empty: bool, ignore: bool) -> bool;
        fn matches_mime_extension(
            extension: &[u8],
            final_extension: &[u8],
            mime_extensions: &[MimeExtension<'_>],
        ) -> bool;
        fn is_shell_integrated(extension: &[u8], windows: bool) -> bool;
        fn prefix_reserved_name(leaf: &[u8]) -> Vec<u8>;
    }
}

fn choose_filename(
    content_disposition_empty: bool,
    suggested_empty: bool,
    default_empty: bool,
    url_valid: bool,
    url_has_no_filename: bool,
) -> ffi::FilenamePlan {
    use ffi::FilenameSource;
    let source = if !content_disposition_empty {
        FilenameSource::ContentDisposition
    } else if !suggested_empty {
        FilenameSource::Suggested
    } else if url_valid && !url_has_no_filename {
        FilenameSource::Url
    } else {
        FilenameSource::None
    };
    ffi::FilenamePlan { source, allow_host_fallback: default_empty && url_valid }
}

fn suggested_extension_policy(
    source: ffi::FilenameSource,
    url_filename_has_query: bool,
    used_fallback: bool,
    force_overwrite: bool,
) -> ffi::ExtensionPolicy {
    // A Content-Disposition filename keeps its extension, including an empty
    // extension. Shell checks still apply to the resulting path.
    let use_mime_type = source != ffi::FilenameSource::ContentDisposition;
    ffi::ExtensionPolicy {
        use_mime_type,
        overwrite: use_mime_type && (force_overwrite || (url_filename_has_query && !used_fallback)),
    }
}

// Native path units are bytes on POSIX and native-endian UTF-16 code units on
// Windows. Reading individual units preserves arbitrary path bytes and unpaired
// surrogates through policy decisions.
fn native_unit(bytes: &[u8]) -> u16 {
    match bytes {
        [byte] => u16::from(*byte),
        [first, second] => u16::from_ne_bytes([*first, *second]),
        _ => unreachable!("invalid native path unit width"),
    }
}

fn native_width(windows: bool) -> usize {
    if windows {
        2
    } else {
        1
    }
}

fn is_trailing_whitespace(unit: u16, windows: bool) -> bool {
    // Match Chromium's kWhitespaceASCII and kWhitespaceWide.
    matches!(unit, 0x09..=0x0d | 0x20)
        || (windows
            && matches!(
                unit,
                0x85 | 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000
            ))
}

// Rewrite the native string in place and return its new length in path units.
fn sanitize(
    bytes: &mut [u8],
    windows: bool,
    replace_trailing: bool,
    require_usable: bool,
) -> usize {
    const DOT: u16 = b'.' as u16;
    const SPACE: u16 = b' ' as u16;
    const UNDERSCORE: u16 = b'_' as u16;
    const DASH: u16 = b'-' as u16;
    const SLASH: u16 = b'/' as u16;
    const BACKSLASH: u16 = b'\\' as u16;

    let wide_underscore = UNDERSCORE.to_ne_bytes();
    let underscore: &[u8] = if windows { &wide_underscore } else { b"_" };
    let width = native_width(windows);

    if replace_trailing {
        // CreateFile strips trailing dots and spaces. Strip those first, then
        // whitespace, and replace the removed units with underscores.
        let Some(last) = bytes
            .chunks_exact(width)
            .map(native_unit)
            .rposition(|unit| !matches!(unit, DOT | SPACE))
        else {
            return 0;
        };
        let Some(last) = bytes[..(last + 1) * width]
            .chunks_exact(width)
            .map(native_unit)
            .rposition(|unit| !is_trailing_whitespace(unit, windows))
        else {
            return 0;
        };
        for unit in bytes[(last + 1) * width..].chunks_exact_mut(width) {
            unit.copy_from_slice(underscore);
        }
    }

    let mut units = bytes.chunks_exact(width).map(native_unit);
    let Some(start) = units.clone().position(|unit| unit != DOT) else {
        return 0;
    };
    // A non-dot unit was found above, so the end is at least start + 1.
    let end = units.rposition(|unit| unit != DOT).unwrap_or(start) + 1;
    let len = end - start;
    bytes.copy_within(start * width..end * width, 0);
    let mut usable = false;
    for unit in bytes[..len * width].chunks_exact_mut(width) {
        match native_unit(unit) {
            SLASH | BACKSLASH => unit.copy_from_slice(underscore),
            DASH | UNDERSCORE => {}
            _ => usable = true,
        }
    }
    if require_usable && !usable {
        0
    } else {
        len
    }
}

fn should_lookup_mime(mime_empty: bool, extension_empty: bool, ignore: bool) -> bool {
    !mime_empty && (extension_empty || ignore)
}

fn matches_mime_extension(
    extension: &[u8],
    final_extension: &[u8],
    mime_extensions: &[ffi::MimeExtension<'_>],
) -> bool {
    // Preserve valid aliases and double extensions such as tar.gz.
    mime_extensions.iter().any(|entry| entry.value == extension || entry.value == final_extension)
}

fn is_shell_integrated(extension: &[u8], windows: bool) -> bool {
    let units = extension.chunks_exact(native_width(windows)).map(native_unit);
    // Windows may interpret an extension enclosed in braces as a CLSID.
    if units.clone().next() == Some(u16::from(b'{'))
        && units.clone().next_back() == Some(u16::from(b'}'))
    {
        return true;
    }

    // LINT.IfChange(ShellIntegratedExtensions)
    [b"local".as_slice(), b"lnk", b"scf", b"url"].iter().any(|name| {
        units
            .clone()
            .map(|unit| u8::try_from(unit).ok().map(|byte| byte.to_ascii_lowercase()))
            .eq(name.iter().copied().map(Some))
    })
    // LINT.ThenChange(//net/base/filename_util_internal.cc:ShellIntegratedExtensions)
}

fn prefix_reserved_name(leaf: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(2 + leaf.len());
    result.extend_from_slice(&u16::from(b'_').to_ne_bytes());
    result.extend_from_slice(leaf);
    result
}
