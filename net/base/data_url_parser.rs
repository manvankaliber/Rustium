// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Share the MIME essence grammar with mime_util.cc.
#[allow(dead_code)]
mod mime_type_parser;

#[cxx::bridge(namespace = "net::data_url_parser")]
mod ffi {
    #[derive(Default)]
    struct Metadata {
        valid: bool,
        mime_type: Vec<u8>,
        charset: Vec<u8>,
        base64_encoded: bool,
    }

    #[derive(Default)]
    struct StrippedBody {
        changed: bool,
        bytes: Vec<u8>,
    }

    struct Response {
        content_type: Vec<u8>,
        mime_type_start: usize,
        mime_type_length: usize,
        clear_body: bool,
    }

    extern "Rust" {
        fn parse_metadata(metadata: &[u8], preserve_parameters: bool) -> Metadata;
        fn strip_body_whitespace(mime_type: &[u8], raw_body: &[u8]) -> StrippedBody;
        fn prepare_response(mime_type: &[u8], charset: &[u8], method: &[u8]) -> Response;
    }
}

const DEFAULT_MIME_TYPE: &[u8] = b"text/plain";
const DEFAULT_CHARSET: &[u8] = b"US-ASCII";
const CHARSET_PREFIX: &[u8] = b"charset=";

fn is_ascii_whitespace(byte: u8) -> bool {
    // Match base::kWhitespaceASCII, including vertical tab.
    matches!(byte, b'\t'..=b'\r' | b' ')
}

fn trim_ascii_whitespace(mut input: &[u8]) -> &[u8] {
    while input.first().is_some_and(|&byte| is_ascii_whitespace(byte)) {
        input = &input[1..];
    }
    while input.last().is_some_and(|&byte| is_ascii_whitespace(byte)) {
        input = &input[..input.len() - 1];
    }
    input
}

fn is_token(value: &[u8]) -> bool {
    // RFC 7230 tchar, matching HttpUtil::IsToken.
    !value.is_empty()
        && value
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte))
}

#[derive(Default)]
struct Parameters<'a> {
    charset: Option<&'a [u8]>,
    base64_encoded: bool,
}

fn parse_legacy_parameters<'a>(
    fields: impl Iterator<Item = &'a [u8]>,
    mime_omitted: bool,
) -> Option<Parameters<'a>> {
    let mut parsed = Parameters::default();
    for field in fields {
        if field.eq_ignore_ascii_case(b"base64") {
            parsed.base64_encoded = true;
        } else if parsed.charset.is_none()
            && field
                .get(..CHARSET_PREFIX.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(CHARSET_PREFIX))
        {
            let value = &field[CHARSET_PREFIX.len()..];
            if !is_token(value) {
                return None;
            }
            parsed.charset = Some(value);
        }
    }
    if mime_omitted && parsed.charset.is_none() {
        parsed.charset = Some(DEFAULT_CHARSET);
    }
    Some(parsed)
}

fn parse_preserved_parameters<'a>(
    fields: impl Iterator<Item = &'a [u8]>,
    mime_omitted: bool,
    keep_other_parameters: bool,
    mime_type: &mut Vec<u8>,
) -> Option<Parameters<'a>> {
    let mut parsed = Parameters::default();
    let mut fields = fields.peekable();
    let mut saw_parameter = false;
    let mut quoted_charset = None;
    while let Some(field) = fields.next() {
        // Only the final field can mark base64 in this mode.
        if field.eq_ignore_ascii_case(b"base64") && fields.peek().is_none() {
            parsed.base64_encoded = true;
            break;
        }
        saw_parameter = true;
        let Some(equals) = field.iter().position(|&byte| byte == b'=') else {
            continue;
        };
        let name = &field[..equals];
        let value = &field[equals + 1..];
        if name.eq_ignore_ascii_case(b"charset") {
            if value.is_empty() {
                continue;
            }
            let value = match value {
                [b'"', inner @ .., b'"'] => inner,
                _ => value,
            };
            if value.starts_with(b" ") {
                // The last leading-space value goes in the MIME parameter list.
                quoted_charset = Some(value);
            } else if !is_token(value) {
                // A later invalid value still fails after a valid charset.
                return None;
            } else if parsed.charset.is_none() {
                parsed.charset = Some(value);
            }
        } else if keep_other_parameters && !name.is_empty() && !name.ends_with(b" ") {
            mime_type.push(b';');
            mime_type.extend_from_slice(field);
            // Delimiters can cut off a quoted value. Restore the closing quote.
            if value.starts_with(b"\"") && (value.len() == 1 || !value.ends_with(b"\"")) {
                mime_type.push(b'"');
            }
        }
    }

    // Even an unrecognized or empty field suppresses the omitted MIME default.
    if mime_omitted && !saw_parameter {
        parsed.charset = Some(DEFAULT_CHARSET);
    }
    if let Some(value) = quoted_charset {
        // This parameter survives an invalid MIME essence and follows all
        // preserved non-charset parameters.
        mime_type.extend_from_slice(b";charset=\"");
        mime_type.extend_from_slice(value);
        mime_type.push(b'"');
    }
    Some(parsed)
}

fn parse_metadata(metadata: &[u8], preserve_parameters: bool) -> ffi::Metadata {
    let mut fields = metadata.split(|&byte| byte == b';').map(trim_ascii_whitespace);
    let essence = fields.next().unwrap_or_default();
    let mime_omitted = essence.is_empty();
    let mime_valid = mime_type_parser::without_parameters(essence).is_some();
    let mut mime_type =
        if mime_valid { essence.to_ascii_lowercase() } else { DEFAULT_MIME_TYPE.to_vec() };

    let parameters = if preserve_parameters {
        parse_preserved_parameters(fields, mime_omitted, mime_valid || mime_omitted, &mut mime_type)
    } else {
        parse_legacy_parameters(fields, mime_omitted)
    };
    let Some(parameters) = parameters else {
        return ffi::Metadata::default();
    };
    let charset = if !mime_omitted && !mime_valid {
        // Invalid MIME overrides the charset but preserves base64 detection.
        DEFAULT_CHARSET
    } else {
        parameters.charset.unwrap_or_default()
    };

    ffi::Metadata {
        valid: true,
        mime_type,
        charset: charset.to_vec(),
        base64_encoded: parameters.base64_encoded,
    }
}

fn strip_body_whitespace(mime_type: &[u8], raw_body: &[u8]) -> ffi::StrippedBody {
    // Match the entire serialized MIME value, including any parameters.
    if mime_type.starts_with(b"text/")
        || mime_type.windows(3).any(|window| window == b"xml")
        || !raw_body.iter().copied().any(is_ascii_whitespace)
    {
        return ffi::StrippedBody::default();
    }
    // Apply the enterprise policy before percent-decoding so escaped
    // whitespace is still available to the caller.
    let bytes = raw_body.iter().copied().filter(|&byte| !is_ascii_whitespace(byte)).collect();
    ffi::StrippedBody { changed: true, bytes }
}

fn prepare_response(mime_type: &[u8], charset: &[u8], method: &[u8]) -> ffi::Response {
    let mut content_type = mime_type.to_vec();
    if !charset.is_empty() {
        content_type.extend_from_slice(b";charset=");
        content_type.extend_from_slice(charset);
    }

    let essence = mime_type.split(|&byte| byte == b';').next().unwrap_or_default();
    let (mime_type_start, mime_type_length) = mime_type_parser::without_parameters(essence)
        // The two tokens are separated by the original slash.
        .map_or((0, 0), |(top, sub)| (top.start, sub.end - top.start));
    ffi::Response {
        content_type,
        mime_type_start,
        mime_type_length,
        clear_body: mime_type_length != 0 && method.eq_ignore_ascii_case(b"HEAD"),
    }
}
