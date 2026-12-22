// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Share strict token and whitespace rules with ParseMimeTypeWithoutParameter.
#[allow(dead_code)]
mod mime_type_parser;

#[cxx::bridge(namespace = "net::mime_policy")]
mod ffi {
    struct ByteRange {
        start: usize,
        length: usize,
    }

    struct MatchResult {
        matched: bool,
        pattern_parameters: usize,
        actual_parameters: usize,
    }

    struct Parameter<'a> {
        name: &'a [u8],
        value: &'a [u8],
    }

    struct ExtensionQuery<'a> {
        skip: bool,
        lookup_exact: bool,
        platform_types: &'a [&'a str],
        table_extensions: Vec<&'a str>,
    }

    struct MultipartPiece<'a> {
        // Zero selects the literal. Other values select a native input.
        source: usize,
        literal: &'a str,
    }

    struct MultipartPart<'a> {
        disposition: &'a [MultipartPiece<'a>],
        content_type: &'a [MultipartPiece<'a>],
        value: &'a [MultipartPiece<'a>],
    }

    struct BoundarySpec {
        random_count: usize,
        alphabet_size: u64,
    }

    struct MultipartBoundary {
        bytes: [u8; 69],
    }

    extern "Rust" {
        fn valid_extension(input: &[u8], code_unit_size: usize) -> bool;
        fn mime_for_extension(extension: &[u8], secondary: bool) -> &'static str;
        fn preferred_extension(mime_type: &[u8]) -> &'static str;
        fn extensions_for_mime(mime_type: &[u8]) -> ExtensionQuery<'static>;
        fn lowercase_ascii(input: &mut [u8]);
        fn matches_mime_type(
            pattern: &[u8],
            actual: &[u8],
            level: i32,
            preserve_diagnostics: bool,
        ) -> MatchResult;
        fn match_parameter_pairs(pattern: &[Parameter<'_>], actual: &[Parameter<'_>]) -> bool;
        fn valid_top_level(input: &[u8]) -> bool;
        fn extract_media_type(input: &[u8], accept_comma_separated: bool) -> ByteRange;
        fn multipart_part(has_filename: bool, has_content_type: bool) -> MultipartPart<'static>;
        fn multipart_final() -> &'static [MultipartPiece<'static>];
        fn multipart_boundary_spec() -> BoundarySpec;
        fn multipart_boundary(choices: &[u8]) -> MultipartBoundary;
    }
}

use std::cmp::Ordering;
use std::collections::BTreeMap;

type Mapping = (&'static str, &'static [&'static str]);

// Primary extension mappings precede platform lookup. Secondary mappings follow
// it. In each table the first occurrence of an extension wins. The first
// extension in a row is preferred when the platform has no preference.
const PRIMARY_MAPPINGS: &[Mapping] = &[
    // Must precede audio/webm .
    ("video/webm", &["webm"]),
    // Must precede audio/mp3
    ("audio/mpeg", &["mp3"]),
    ("application/wasm", &["wasm"]),
    ("application/x-chrome-extension", &["crx"]),
    ("application/xhtml+xml", &["xhtml", "xht", "xhtm"]),
    ("audio/flac", &["flac"]),
    ("audio/matroska", &["mka"]),
    ("audio/mp3", &["mp3"]),
    ("audio/ogg", &["ogg", "oga", "opus"]),
    ("audio/wav", &["wav"]),
    ("audio/webm", &["webm"]),
    ("audio/x-m4a", &["m4a"]),
    ("image/avif", &["avif"]),
    ("image/gif", &["gif"]),
    ("image/jpeg", &["jpeg", "jpg", "jpe"]),
    ("image/jxl", &["jxl"]),
    ("image/png", &["png"]),
    ("image/apng", &["png", "apng"]),
    ("image/svg+xml", &["svg", "svgz"]),
    ("image/webp", &["webp"]),
    ("multipart/related", &["mht", "mhtml"]),
    ("text/css", &["css"]),
    ("text/html", &["html", "htm", "shtml", "shtm"]),
    ("text/javascript", &["js", "mjs"]),
    ("text/xml", &["xml"]),
    ("video/matroska", &["mkv"]),
    ("video/mp4", &["mp4", "m4v"]),
    ("video/ogg", &["ogv", "ogm"]),
    // This is a primary mapping (overrides the platform) rather than secondary
    // to work around an issue when Excel is installed on Windows. Excel
    // registers csv as application/vnd.ms-excel instead of text/csv from RFC
    // 4180. See https://crbug.com/139105.
    ("text/csv", &["csv"]),
];

const SECONDARY_MAPPINGS: &[Mapping] = &[
    // Must precede image/vnd.microsoft.icon .
    ("image/x-icon", &["ico"]),
    ("application/epub+zip", &["epub"]),
    ("application/font-woff", &["woff"]),
    ("application/gzip", &["gz", "tgz"]),
    ("application/javascript", &["js"]),
    ("application/json", &["json"]), // Per http://www.ietf.org/rfc/rfc4627.txt.
    ("application/msword", &["doc", "dot"]),
    ("application/octet-stream", &["bin", "exe", "com"]),
    ("application/pdf", &["pdf"]),
    ("application/pkcs7-mime", &["p7m", "p7c", "p7z"]),
    ("application/pkcs7-signature", &["p7s"]),
    ("application/postscript", &["ps", "eps", "ai"]),
    ("application/rdf+xml", &["rdf"]),
    ("application/rss+xml", &["rss"]),
    ("application/rtf", &["rtf"]),
    ("application/vnd.android.package-archive", &["apk"]),
    ("application/vnd.mozilla.xul+xml", &["xul"]),
    ("application/vnd.ms-excel", &["xls"]),
    ("application/vnd.ms-powerpoint", &["ppt"]),
    ("application/vnd.openxmlformats-officedocument.presentationml.presentation", &["pptx"]),
    ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", &["xlsx"]),
    ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", &["docx"]),
    ("application/x-gzip", &["gz", "tgz"]),
    ("application/x-mpegurl", &["m3u8"]),
    ("application/x-shockwave-flash", &["swf", "swl"]),
    ("application/x-tar", &["tar"]),
    ("application/x-x509-ca-cert", &["cer", "crt"]),
    ("application/zip", &["zip"]),
    // This is the platform mapping on recent versions of Windows 10.
    ("audio/webm", &["weba"]),
    ("image/bmp", &["bmp"]),
    ("image/jpeg", &["jfif", "pjpeg", "pjp"]),
    ("image/tiff", &["tiff", "tif"]),
    ("image/vnd.microsoft.icon", &["ico"]),
    ("image/x-png", &["png"]),
    ("image/x-xbitmap", &["xbm"]),
    ("message/rfc822", &["eml"]),
    ("text/calendar", &["ics"]),
    ("text/html", &["ehtml"]),
    ("text/markdown", &["md"]),
    ("text/plain", &["txt", "text"]),
    ("text/vtt", &["vtt"]),
    ("text/x-sh", &["sh"]),
    ("text/xml", &["xsl", "xbl", "xslt"]),
    ("video/mpeg", &["mpeg", "mpg", "mpe"]),
];

// Platform queries used to expand a subtype wildcard, in lookup order.
// Image and audio sets originate from W3Schools and the Mozilla plugin docs.
// The font set follows RFC 8081.
const STANDARD_IMAGE_TYPES: &[&str] = &[
    "image/avif",
    "image/bmp",
    "image/cis-cod",
    "image/gif",
    "image/heic",
    "image/heif",
    "image/ief",
    "image/jpeg",
    "image/jxl",
    "image/webp",
    "image/pict",
    "image/pipeg",
    "image/png",
    "image/svg+xml",
    "image/tiff",
    "image/vnd.microsoft.icon",
    "image/x-cmu-raster",
    "image/x-cmx",
    "image/x-icon",
    "image/x-portable-anymap",
    "image/x-portable-bitmap",
    "image/x-portable-graymap",
    "image/x-portable-pixmap",
    "image/x-rgb",
    "image/x-xbitmap",
    "image/x-xpixmap",
    "image/x-xwindowdump",
];

const STANDARD_AUDIO_TYPES: &[&str] = &[
    "audio/aac",
    "audio/aiff",
    "audio/amr",
    "audio/basic",
    "audio/flac",
    "audio/matroska",
    "audio/midi",
    "audio/mp3",
    "audio/mp4",
    "audio/mpeg",
    "audio/mpeg3",
    "audio/ogg",
    "audio/vorbis",
    "audio/wav",
    "audio/webm",
    "audio/x-m4a",
    "audio/x-ms-wma",
    "audio/vnd.rn-realaudio",
    "audio/vnd.wave",
];

const STANDARD_FONT_TYPES: &[&str] =
    &["font/collection", "font/otf", "font/sfnt", "font/ttf", "font/woff", "font/woff2"];

const STANDARD_VIDEO_TYPES: &[&str] = &[
    "video/avi",
    "video/divx",
    "video/flc",
    "video/matroska",
    "video/mp4",
    "video/mpeg",
    "video/ogg",
    "video/quicktime",
    "video/sd-video",
    "video/webm",
    "video/x-dv",
    "video/x-m4v",
    "video/x-mpeg",
    "video/x-ms-asf",
    "video/x-ms-wmv",
];

fn valid_extension(input: &[u8], code_unit_size: usize) -> bool {
    // The limit counts native path code units and the NUL check examines
    // complete code units.
    input.len() / code_unit_size <= 65_536
        && !input.chunks_exact(code_unit_size).any(|unit| unit.iter().all(|&b| b == 0))
}

fn mime_for_extension(extension: &[u8], secondary: bool) -> &'static str {
    let mappings = if secondary { SECONDARY_MAPPINGS } else { PRIMARY_MAPPINGS };
    mappings
        .iter()
        .find_map(|&(mime_type, extensions)| {
            extensions
                .iter()
                .any(|ext| extension.eq_ignore_ascii_case(ext.as_bytes()))
                .then_some(mime_type)
        })
        .unwrap_or("")
}

fn all_mappings() -> impl Iterator<Item = &'static Mapping> {
    PRIMARY_MAPPINGS.iter().chain(SECONDARY_MAPPINGS)
}

fn preferred_extension(mime_type: &[u8]) -> &'static str {
    // The platform may report a preference for this type. Only the built-in
    // fallback suppresses it.
    if mime_type == b"application/octet-stream" {
        return "";
    }
    all_mappings()
        .find_map(|&(mime, extensions)| (mime_type == mime.as_bytes()).then_some(extensions[0]))
        .unwrap_or("")
}

fn extensions_for_mime(mime_type: &[u8]) -> ffi::ExtensionQuery<'static> {
    let skip = mime_type == b"*" || mime_type == b"*/*";
    let prefix = mime_type.strip_suffix(b"*").filter(|prefix| prefix.ends_with(b"/"));
    let platform_types = match prefix {
        Some(p) if p.eq_ignore_ascii_case(b"image/") => STANDARD_IMAGE_TYPES,
        Some(p) if p.eq_ignore_ascii_case(b"audio/") => STANDARD_AUDIO_TYPES,
        Some(p) if p.eq_ignore_ascii_case(b"font/") => STANDARD_FONT_TYPES,
        Some(p) if p.eq_ignore_ascii_case(b"video/") => STANDARD_VIDEO_TYPES,
        _ => &[],
    };
    let mut table_extensions = Vec::new();
    if !skip {
        for &(mime, extensions) in all_mappings() {
            let mime = mime.as_bytes();
            let matches = match prefix {
                Some(prefix) => starts_ascii_case_insensitive(mime, prefix),
                None => mime.eq_ignore_ascii_case(mime_type),
            };
            if matches {
                table_extensions.extend_from_slice(extensions);
            }
        }
    }
    ffi::ExtensionQuery {
        skip,
        lookup_exact: !skip && prefix.is_none(),
        platform_types,
        table_extensions,
    }
}

fn lowercase_ascii(input: &mut [u8]) {
    input.make_ascii_lowercase();
}

fn starts_ascii_case_insensitive(input: &[u8], prefix: &[u8]) -> bool {
    input.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn matches_base(pattern: &[u8], actual: &[u8], level: i32) -> bool {
    let Some(star) = pattern.iter().position(|&b| b == b'*') else {
        return pattern.eq_ignore_ascii_case(actual);
    };

    // Values match the public C++ MimeTypeValidationLevel enum. As in the
    // native API, unrecognized nonzero levels use slash-only validation.
    if level == 2 {
        let Some((top, sub)) = mime_type_parser::without_parameters(actual) else {
            return false;
        };
        // Wildcard validation uses the untrimmed HTTP tokens.
        if top.start != 0 || sub.end != actual.len() {
            return false;
        }
    } else if level != 0 && actual.iter().filter(|&&b| b == b'/').count() != 1 {
        return false;
    }

    if pattern == b"*" || pattern == b"*/*" {
        return true;
    }

    let (left, right) = (&pattern[..star], &pattern[star + 1..]);
    // The wildcard may match an empty string but its neighbors cannot overlap.
    actual.len() >= left.len() + right.len()
        && starts_ascii_case_insensitive(actual, left)
        && actual[actual.len() - right.len()..].eq_ignore_ascii_case(right)
}

// Matching has historically used the generic key/value splitter, whose byte
// rules differ from ParseMimeType's MIME parameter grammar. Trim whole
// semicolon-delimited segments, then skip the run of '=' after each key.
fn parameter_segments(input: &[u8]) -> impl Iterator<Item = &[u8]> {
    fn whitespace(byte: &u8) -> bool {
        matches!(*byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0b' | b'\x0c')
    }
    input
        .split(|&b| b == b';')
        .map(|segment| {
            let Some(start) = segment.iter().position(|b| !whitespace(b)) else {
                return &[][..];
            };
            let end = segment.iter().rposition(|b| !whitespace(b)).unwrap() + 1;
            &segment[start..end]
        })
        .filter(|segment| !segment.is_empty())
}

fn parameter_pair(segment: &[u8]) -> ((&[u8], &[u8]), bool) {
    let Some(end) = segment.iter().position(|&b| b == b'=') else {
        return ((b"", b""), true);
    };
    let key = &segment[..end];
    let Some(value) = segment[end..].iter().position(|&b| b != b'=') else {
        return ((key, b""), true);
    };
    ((key, &segment[end + value..]), false)
}

#[derive(Clone, Copy, Eq)]
struct ParameterName<'a>(&'a [u8]);

impl PartialEq for ParameterName<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(other.0)
    }
}

impl Ord for ParameterName<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.iter().map(u8::to_ascii_lowercase).cmp(other.0.iter().map(u8::to_ascii_lowercase))
    }
}

impl PartialOrd for ParameterName<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parameter_map<'a>(
    pairs: impl Iterator<Item = (&'a [u8], &'a [u8])>,
) -> BTreeMap<ParameterName<'a>, &'a [u8]> {
    let mut result = BTreeMap::new();
    for (name, value) in pairs {
        // Last value wins, irrespective of how the name was capitalized.
        result.insert(ParameterName(name), value);
    }
    result
}

fn parameters_match<'a>(
    pattern: impl Iterator<Item = (&'a [u8], &'a [u8])>,
    actual: impl Iterator<Item = (&'a [u8], &'a [u8])>,
) -> bool {
    let pattern = parameter_map(pattern);
    let actual = parameter_map(actual);
    pattern.len() <= actual.len()
        && pattern.iter().all(|(name, value)| actual.get(name) == Some(value))
}

fn match_parameter_pairs(pattern: &[ffi::Parameter<'_>], actual: &[ffi::Parameter<'_>]) -> bool {
    parameters_match(
        pattern.iter().map(|p| (p.name, p.value)),
        actual.iter().map(|p| (p.name, p.value)),
    )
}

fn matches_mime_type(
    pattern: &[u8],
    actual: &[u8],
    level: i32,
    preserve_diagnostics: bool,
) -> ffi::MatchResult {
    let mut result =
        ffi::MatchResult { matched: false, pattern_parameters: 0, actual_parameters: 0 };
    if pattern.is_empty() {
        return result;
    }
    let pattern_end = pattern.iter().position(|&b| b == b';').unwrap_or(pattern.len());
    let actual_end = actual.iter().position(|&b| b == b';').unwrap_or(actual.len());
    if !matches_base(&pattern[..pattern_end], &actual[..actual_end], level) {
        return result;
    }
    if pattern_end == pattern.len() {
        result.matched = true;
        return result;
    }
    if actual_end == actual.len() {
        return result;
    }

    let pattern = || parameter_segments(&pattern[pattern_end + 1..]).map(parameter_pair);
    let actual = || parameter_segments(&actual[actual_end + 1..]).map(parameter_pair);
    if preserve_diagnostics && pattern().chain(actual()).any(|(_, malformed)| malformed) {
        result.pattern_parameters = pattern_end + 1;
        result.actual_parameters = actual_end + 1;
    } else {
        result.matched =
            parameters_match(pattern().map(|(pair, _)| pair), actual().map(|(pair, _)| pair));
    }
    result
}

fn valid_top_level(input: &[u8]) -> bool {
    // https://www.iana.org/assignments/media-types/media-types.xhtml
    const LEGAL: &[&[u8]] = &[
        b"application",
        b"audio",
        b"example",
        b"font",
        b"image",
        b"message",
        b"model",
        b"multipart",
        b"text",
        b"video",
    ];
    LEGAL.iter().any(|legal| input.eq_ignore_ascii_case(legal))
        || (input.len() > 2
            && starts_ascii_case_insensitive(input, b"x-")
            && !input.eq_ignore_ascii_case(b"x-scheme-handler"))
}

fn extract_media_type(input: &[u8], accept_comma_separated: bool) -> ffi::ByteRange {
    let end = input
        .iter()
        .position(|&b| b == b';' || (accept_comma_separated && b == b','))
        .unwrap_or(input.len());
    match mime_type_parser::without_parameters(&input[..end]) {
        Some((top, sub)) => ffi::ByteRange { start: top.start, length: sub.end - top.start },
        None => ffi::ByteRange { start: 0, length: 0 },
    }
}

const BOUNDARY: usize = 1;
const NAME: usize = 2;
const FILENAME: usize = 3;
const CONTENT_TYPE: usize = 4;
const VALUE: usize = 5;

const fn literal(literal: &'static str) -> ffi::MultipartPiece<'static> {
    ffi::MultipartPiece { source: 0, literal }
}

const fn input(source: usize) -> ffi::MultipartPiece<'static> {
    ffi::MultipartPiece { source, literal: "" }
}

const DISPOSITION_START: &str = "\r\nContent-Disposition: form-data; name=\"";

fn multipart_part(has_filename: bool, has_content_type: bool) -> ffi::MultipartPart<'static> {
    const DISPOSITION: &[ffi::MultipartPiece<'static>] = &[
        literal("--"),
        input(BOUNDARY),
        literal(DISPOSITION_START),
        input(NAME),
        literal("\"\r\n"),
    ];
    const FILE_DISPOSITION: &[ffi::MultipartPiece<'static>] = &[
        literal("--"),
        input(BOUNDARY),
        literal(DISPOSITION_START),
        input(NAME),
        literal("\"; filename=\""),
        input(FILENAME),
        literal("\"\r\n"),
    ];
    const TYPE_HEADER: &[ffi::MultipartPiece<'static>] =
        &[literal("Content-Type: "), input(CONTENT_TYPE), literal("\r\n")];
    const BODY: &[ffi::MultipartPiece<'static>] = &[literal("\r\n"), input(VALUE), literal("\r\n")];

    ffi::MultipartPart {
        disposition: if has_filename { FILE_DISPOSITION } else { DISPOSITION },
        content_type: if has_content_type { TYPE_HEADER } else { &[] },
        value: BODY,
    }
}

fn multipart_final() -> &'static [ffi::MultipartPiece<'static>] {
    const FINAL: &[ffi::MultipartPiece<'static>] =
        &[literal("--"), input(BOUNDARY), literal("--\r\n")];
    FINAL
}

// The RFC 1341 boundary can contain additional punctuation. Some servers
// reject it. See https://github.com/whatwg/html/issues/6424 and
// https://issues.chromium.org/issues/40451606.
const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
const BOUNDARY_SIZE: usize = 69;
const BOUNDARY_PREFIX: &[u8] = b"----MultipartBoundary--";
const BOUNDARY_SUFFIX: &[u8] = b"----";
const RANDOM_COUNT: usize = BOUNDARY_SIZE - BOUNDARY_PREFIX.len() - BOUNDARY_SUFFIX.len();

fn multipart_boundary_spec() -> ffi::BoundarySpec {
    ffi::BoundarySpec { random_count: RANDOM_COUNT, alphabet_size: ALPHABET.len() as u64 }
}

fn multipart_boundary(choices: &[u8]) -> ffi::MultipartBoundary {
    let mut bytes = [0; BOUNDARY_SIZE];
    let (prefix, rest) = bytes.split_at_mut(BOUNDARY_PREFIX.len());
    let (random, suffix) = rest.split_at_mut(RANDOM_COUNT);
    assert_eq!(choices.len(), random.len());
    prefix.copy_from_slice(BOUNDARY_PREFIX);
    for (byte, &choice) in random.iter_mut().zip(choices) {
        *byte = ALPHABET[usize::from(choice)];
    }
    suffix.copy_from_slice(BOUNDARY_SUFFIX);
    ffi::MultipartBoundary { bytes }
}
