// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::HashSet;

use super::lws;

#[cxx::bridge(namespace = "net::http_preferences")]
mod ffi {
    struct LanguageCodeViolation {
        has_semicolon_or_space: bool,
        has_non_ascii: bool,
    }

    #[derive(Default)]
    struct ExpandedLanguages {
        bytes: Vec<u8>,
        violations: Vec<LanguageCodeViolation>,
    }

    #[derive(Default)]
    struct EncodingList {
        replace: bool,
        valid: bool,
        bytes: Vec<u8>,
        lengths: Vec<usize>,
    }

    extern "Rust" {
        fn expand_language_list(input: &[u8], check_codes: bool) -> ExpandedLanguages;
        fn generate_accept_language(input: &[u8]) -> Vec<u8>;
        fn parse_encodings(input: &[u8], accept: bool) -> EncodingList;
    }
}

fn trim(mut bytes: &[u8], is_whitespace: impl Fn(u8) -> bool) -> &[u8] {
    while bytes.first().is_some_and(|&byte| is_whitespace(byte)) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(|&byte| is_whitespace(byte)) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn language_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c')
}

fn expand_language_list<'a>(input: &'a [u8], check_codes: bool) -> ffi::ExpandedLanguages {
    let mut expanded = ffi::ExpandedLanguages::default();
    if input.is_empty() {
        return expanded;
    }

    let mut seen = HashSet::new();
    let mut add = |code: &'a [u8]| {
        if check_codes {
            // The old find_first_of call uses a C string ending at the NUL.
            let has_semicolon_or_space = code.iter().any(|&byte| matches!(byte, b';' | b' '));
            let has_non_ascii = !code.is_ascii();
            if has_semicolon_or_space || has_non_ascii {
                expanded
                    .violations
                    .push(ffi::LanguageCodeViolation { has_semicolon_or_space, has_non_ascii });
            }
        }

        if seen.insert(code) {
            // A leading empty code marks the code as seen without emitting a comma.
            if !expanded.bytes.is_empty() {
                expanded.bytes.push(b',');
            }
            expanded.bytes.extend_from_slice(code);
        }
    };

    let mut languages = input
        .split(|&byte| byte == b',')
        .map(|language| {
            let language = trim(language, language_whitespace);
            let primary = language.split(|&byte| byte == b'-').next().unwrap_or_default();
            (language, trim(primary, language_whitespace))
        })
        .peekable();

    while let Some((language, primary)) = languages.next() {
        add(language);
        // RFC 5646 reserves 'x' and 'i'. Otherwise add the primary subtag
        // after the last consecutive language with that subtag.
        if !matches!(primary, b"x" | b"i")
            && languages.peek().is_none_or(|&(_, next_primary)| primary != next_primary)
        {
            add(primary);
        }
    }
    expanded
}

fn comma_tokens(input: &[u8]) -> impl Iterator<Item = &[u8]> {
    input.split(|&byte| byte == b',').filter(|entry| !entry.is_empty())
}

fn generate_accept_language(input: &[u8]) -> Vec<u8> {
    let mut languages = comma_tokens(input);
    let Some(first) = languages.next() else {
        return Vec::new();
    };

    // The first quality is implicit. Subsequent qualities bottom out at 0.1.
    let mut header = first.to_vec();
    let mut quality_digit = b'9';
    for language in languages {
        header.push(b',');
        header.extend_from_slice(language);
        header.extend_from_slice(b";q=0.");
        header.push(quality_digit);
        quality_digit = (quality_digit - 1).max(b'1');
    }
    header
}

fn nonzero_quality(params: &[u8]) -> Option<bool> {
    let mut parts = params.splitn(2, |&byte| byte == b'=');
    if !trim(parts.next()?, lws).eq_ignore_ascii_case(b"q") {
        return None;
    }

    let quality = trim(parts.next()?, lws);
    match quality {
        // This accepts "1." but the zero form below requires a digit after '.'.
        [b'1', ..] if b"1.000".starts_with(quality) => Some(true),
        b"0" => Some(false),
        [b'0', b'.', digits @ ..]
            if (1..=3).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit) =>
        {
            Some(digits.iter().any(|&digit| digit != b'0'))
        }
        _ => None,
    }
}

fn append_encoding(out: &mut ffi::EncodingList, encoding: &[u8]) {
    out.bytes.extend(encoding.iter().map(u8::to_ascii_lowercase));
    out.lengths.push(encoding.len());
}

fn finish_accept_encoding(out: &mut ffi::EncodingList) {
    // A successful parse with no enabled entries yields only the wildcard.
    if out.lengths.is_empty() {
        append_encoding(out, b"*");
        return;
    }

    let mut identity = false;
    let (mut gzip, mut x_gzip, mut compress, mut x_compress) = (false, false, false, false);
    let mut bytes = out.bytes.as_slice();
    for &length in &out.lengths {
        let (encoding, rest) = bytes.split_at(length);
        bytes = rest;
        match encoding {
            b"identity" => identity = true,
            b"gzip" => gzip = true,
            b"x-gzip" => x_gzip = true,
            b"compress" => compress = true,
            b"x-compress" => x_compress = true,
            _ => {}
        }
    }

    if !identity {
        append_encoding(out, b"identity");
    }
    for (name, alias, seen_name, seen_alias) in [
        (b"gzip".as_slice(), b"x-gzip".as_slice(), gzip, x_gzip),
        (b"compress".as_slice(), b"x-compress".as_slice(), compress, x_compress),
    ] {
        match (seen_name, seen_alias) {
            (true, false) => append_encoding(out, alias),
            (false, true) => append_encoding(out, name),
            _ => {}
        }
    }
}

fn parse_encodings(input: &[u8], accept: bool) -> ffi::EncodingList {
    let mut out = ffi::EncodingList::default();
    let forbidden: &[u8] = if accept { b"\"" } else { b"\"=;*" };
    if input.iter().any(|byte| forbidden.contains(byte)) {
        // Whole-header rejection leaves the caller's existing set alone.
        return out;
    }

    out.replace = true;
    for entry in comma_tokens(input) {
        let mut parts = entry.splitn(2, |&byte| byte == b';');
        let encoding = trim(parts.next().unwrap_or_default(), lws);
        if encoding.iter().copied().any(lws) {
            return out;
        }
        if let Some(params) = parts.next() {
            match nonzero_quality(params) {
                Some(true) => {}
                Some(false) => continue,
                None => return out,
            }
        }
        // Nonempty tokens that trim to an empty coding still enter the set.
        append_encoding(&mut out, encoding);
    }

    if accept {
        finish_accept_encoding(&mut out);
    }
    out.valid = true;
    out
}
