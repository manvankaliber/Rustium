// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Byte offsets deliberately refer to the unmodified C++ raw_headers_ buffer.
#[cxx::bridge(namespace = "net::response_headers_rust")]
mod ffi {
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Header {
        name_begin: usize,
        name_end: usize,
        value_begin: usize,
        value_end: usize,
    }
    struct Normalized {
        found: bool,
        bytes: Vec<u8>,
    }
    struct Version {
        major: u16,
        minor: u16,
        error: u8,
    }
    struct Status {
        suffix: Vec<u8>,
        code: i32,
        missing: bool,
        text_has_null: bool,
    }
    struct Heuristic {
        valid: bool,
        micros: i64,
    }
    struct Seconds {
        valid: bool,
        seconds: i64,
    }
    struct CacheControl {
        restricted: bool,
        immutable: bool,
        must_revalidate: bool,
        has_max_age: bool,
        max_age: i64,
        has_stale: bool,
        stale: i64,
    }
    #[derive(PartialEq, Eq)]
    enum Edit {
        Append,
        Set,
        Remove,
        RemoveLine,
    }
    struct Parsed {
        fields: Vec<Header>,
        major: u16,
        minor: u16,
        version_error: u8,
        version_changed: bool,
        no_status: bool,
        missing_code: bool,
        code: i32,
    }
    struct Field<'a> {
        name: &'a [u8],
        value: &'a [u8],
    }
    struct Freshness {
        check_immutable: bool,
        lookup_dates: bool,
        consider_modified: bool,
        micros: i64,
        stale_seconds: i64,
    }
    extern "Rust" {
        fn parse_response(input: &[u8], output: Pin<&mut CxxString>) -> Parsed;
        fn build_response(
            output: &mut [u8],
            major: u16,
            minor: u16,
            status: &[u8],
            fields: &[Field],
        ) -> Vec<Header>;
        fn status_text(raw: &[u8]) -> &[u8];
        fn update_range(
            raw: &[u8],
            headers: &[Header],
            first: i64,
            last: i64,
            size: i64,
            replace: bool,
        ) -> Vec<u8>;
        fn redirect_code(code: i32) -> bool;
        fn redirect_location(
            raw: &[u8],
            headers: &[Header],
            code: i32,
            materialize: bool,
        ) -> Normalized;
        fn integer_value(raw: &[u8], headers: &[Header], name: &[u8]) -> i64;
        fn age_seconds(raw: &[u8], headers: &[Header]) -> i64;
        fn freshness(raw: &[u8], headers: &[Header], code: i32, finite_max: i64) -> Freshness;
        fn apply_dates(
            plan: &mut Freshness,
            code: i32,
            has_expires: bool,
            expires_delta: i64,
            has_modified: bool,
            modified_delta: i64,
        );
        fn edit_header(
            raw: &[u8],
            headers: &[Header],
            operation: Edit,
            name: &[u8],
            value: &[u8],
        ) -> Vec<u8>;
        fn remove_headers(raw: &[u8], headers: &[Header], names: &CxxVector<CxxString>) -> Vec<u8>;
        fn replace_status(raw: &[u8], headers: &[Header], status: &[u8]) -> Vec<u8>;
        fn update_headers(
            raw: &[u8],
            headers: &[Header],
            fresh: &[u8],
            replacements: &[Header],
        ) -> Vec<u8>;
        fn serialize(raw: &[u8], headers: &[Header], options: i32) -> Vec<u8>;
        fn cookie_response_header(name: &[u8]) -> bool;
        fn parse_seconds(value: &[u8], finite_max: i64) -> Seconds;
        fn corrected_initial_age(response_minus_date: i64, age: i64, response_delay: i64) -> i64;
        fn validation_type(freshness_us: i64, staleness_us: i64, age_us: i64) -> u8;
        fn is_keep_alive(raw: &[u8], headers: &[Header], major: u16, minor: u16) -> bool;
        fn parse_status(status: &[u8]) -> Status;
        fn is_continuation(self: &Header) -> bool;
        fn same_headers(left: &[Header], right: &[Header]) -> bool;
        fn find_header(raw: &[u8], headers: &[Header], from: usize, name: &[u8]) -> usize;
        fn next_line(headers: &[Header], from: usize, line: &mut Header) -> usize;
        fn next_entry(
            raw: &[u8],
            headers: &[Header],
            from: usize,
            name: &[u8],
            entry: &mut Header,
        ) -> usize;
        fn normalized(raw: &[u8], headers: &[Header], name: &[u8]) -> Normalized;
        fn has_value(raw: &[u8], headers: &[Header], name: &[u8], value: &[u8]) -> bool;
    }
}

// Produce the raw representation in the final C++ string. The API exposes
// that string by const reference, so retain its storage across reparses.
fn parse_response(input: &[u8], mut output: std::pin::Pin<&mut cxx::CxxString>) -> ffi::Parsed {
    let line = status_line(input);
    let tail = input.get(line.len() + 1..).unwrap_or_default();
    let version = parse_version(line);
    let normalized =
        normalize_version(version.major, version.minor, tail.first().is_some_and(|&c| c != 0));
    let space = line.iter().position(|&b| b == b' ');
    let status = space.map_or_else(|| parse_status(b"200 OK"), |i| parse_status(&line[i + 1..]));
    let prefix = match (normalized.major, normalized.minor) {
        (0, 9) => b"HTTP/0.9",
        (2, 0) => b"HTTP/2.0",
        (1, 1) => b"HTTP/1.1",
        _ => b"HTTP/1.0",
    };
    output.as_mut().clear();
    let start = prefix.len() + status.suffix.len() + 1;
    output.as_mut().reserve(start + tail.len() + 1);
    output.as_mut().push_bytes(prefix);
    output.as_mut().push_bytes(&status.suffix);
    output.as_mut().push_bytes(b"\0");
    if !tail.is_empty() {
        output.as_mut().push_bytes(tail);
    }
    // A one-byte tail containing a null already follows the status terminator.
    let padding = if tail.is_empty() {
        1
    } else if tail.ends_with(b"\0\0") || tail == b"\0" {
        0
    } else if tail.ends_with(b"\0") {
        1
    } else {
        2
    };
    if padding > 0 {
        output.as_mut().push_bytes(&b"\0\0"[..padding]);
    }
    ffi::Parsed {
        fields: parse_headers(output.as_bytes(), start),
        major: normalized.major,
        minor: normalized.minor,
        version_error: version.error,
        version_changed: (version.major, version.minor) != (normalized.major, normalized.minor),
        no_status: space.is_none(),
        missing_code: status.missing,
        code: status.code,
    }
}

// HTTP/2 and HTTP/3 supply fields directly. Write the already-sized destination
// once, indexing names and values at the same time. No C++ buffer borrow is
// kept when this function returns.
fn build_response(
    output: &mut [u8],
    major: u16,
    minor: u16,
    status: &[u8],
    fields: &[ffi::Field<'_>],
) -> Vec<ffi::Header> {
    // Reserve room for every possible list item, including quoted commas.
    // The total is bounded by the size of the checked destination buffer.
    let commas: usize =
        fields.iter().map(|field| field.value.iter().filter(|&&b| b == b',').count()).sum();
    let mut index = Vec::with_capacity(fields.len() + commas);
    output[..8].copy_from_slice(b"HTTP/0.0");
    output[5] += major as u8;
    output[7] += minor as u8;
    let mut at = 8 + status.len();
    output[8..at].copy_from_slice(status);
    output[at] = 0;
    at += 1;
    for field in fields {
        let name_begin = at;
        let name_end = at + field.name.len();
        output[at..name_end].copy_from_slice(field.name);
        output[name_end] = b':';
        let first = name_end + 1;
        at = first + field.value.len();
        output[first..at].copy_from_slice(field.value);
        output[at] = 0;
        let mut start = first;
        let mut end = at;
        while start < end && matches!(output[start], b' ' | b'\t') {
            start += 1;
        }
        while start < end && matches!(output[end - 1], b' ' | b'\t') {
            end -= 1;
        }
        if commas != 0 && field.value.contains(&b',') {
            append_header_values(&mut index, output, name_begin, name_end, start, end);
        } else {
            index.push(ffi::Header { name_begin, name_end, value_begin: start, value_end: end });
        }
        at += 1;
    }
    output[at] = 0;
    assert_eq!(at + 1, output.len());
    index
}

fn status_text(raw: &[u8]) -> &[u8] {
    status_line(raw).splitn(3, |&c| c == b' ').nth(2).unwrap_or_default()
}

fn update_range(
    raw: &[u8],
    headers: &[ffi::Header],
    first: i64,
    last: i64,
    size: i64,
    replace: bool,
) -> Vec<u8> {
    let status = if replace { b"HTTP/1.1 206 Partial Content" } else { status_line(raw) };
    let mut out = with_status(status, raw.len());
    for line in lines(headers) {
        if !line.matches(raw, b"content-length") && !line.matches(raw, b"content-range") {
            copy_line(&mut out, raw, line);
        }
    }
    let range = format!("bytes {first}-{last}/{size}");
    let length = last.wrapping_sub(first).wrapping_add(1).to_string();
    write_field(&mut out, b"Content-Range", range.as_bytes());
    write_field(&mut out, b"Content-Length", length.as_bytes());
    out.push(0);
    out
}

fn redirect_code(code: i32) -> bool {
    matches!(code, 301 | 302 | 303 | 307 | 308)
}

fn redirect_location(
    raw: &[u8],
    headers: &[ffi::Header],
    code: i32,
    materialize: bool,
) -> ffi::Normalized {
    let mut result = ffi::Normalized { found: false, bytes: Vec::new() };
    if !redirect_code(code) {
        return result;
    }
    if let Some(h) =
        headers.iter().find(|h| h.value_begin != h.value_end && h.matches(raw, b"location"))
    {
        result.found = true;
        if materialize {
            // Escape only bytes outside ASCII. Preserve existing escapes and
            // malformed UTF-8 bytes without Unicode replacement.
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            result.bytes.reserve(h.value_end - h.value_begin);
            for &byte in &raw[h.value_begin..h.value_end] {
                if byte.is_ascii() {
                    result.bytes.push(byte);
                } else {
                    result.bytes.extend_from_slice(&[
                        b'%',
                        HEX[usize::from(byte >> 4)],
                        HEX[usize::from(byte & 15)],
                    ]);
                }
            }
        }
    }
    result
}

fn first_value<'a>(raw: &'a [u8], headers: &[ffi::Header], name: &[u8]) -> Option<&'a [u8]> {
    let h = headers.iter().find(|h| h.matches(raw, name))?;
    Some(&raw[h.value_begin..h.value_end])
}

fn integer_value(raw: &[u8], headers: &[ffi::Header], name: &[u8]) -> i64 {
    // The historical StringToInt64 path accepts "-0" but rejects a leading '+'.
    first_value(raw, headers, name)
        .and_then(|v| parse_number_core::parse_i64(v, 1, false).ok())
        .filter(|&v| v >= 0)
        .unwrap_or(-1)
}

fn age_seconds(raw: &[u8], headers: &[ffi::Header]) -> i64 {
    let Some(value) = first_value(raw, headers, b"age") else { return -1 };
    match parse_number_core::parse_u32(value, 0, true) {
        Ok(seconds) => i64::from(seconds),
        Err(parse_number_core::ParseError::Overflow) => i64::from(u32::MAX),
        Err(_) => -1,
    }
}

fn freshness(raw: &[u8], headers: &[ffi::Header], code: i32, finite_max: i64) -> ffi::Freshness {
    let cc = cache_control(raw, headers, finite_max);
    let mut plan = ffi::Freshness {
        check_immutable: false,
        lookup_dates: false,
        consider_modified: false,
        micros: 0,
        stale_seconds: 0,
    };
    if cc.restricted {
        return plan;
    }
    if has_value(raw, headers, b"pragma", b"no-cache") {
        if !cc.immutable {
            return plan;
        }
        // Query the native feature only when it can affect the decision.
        plan.check_immutable = true;
    }
    if !cc.must_revalidate && cc.has_stale {
        plan.stale_seconds = cc.stale;
    }
    if cc.has_max_age {
        plan.micros = cc.max_age.saturating_mul(1_000_000);
    } else {
        plan.lookup_dates = true;
        plan.consider_modified = use_last_modified_heuristic(code, cc.must_revalidate);
    }
    plan
}

fn apply_dates(
    plan: &mut ffi::Freshness,
    code: i32,
    has_expires: bool,
    expires_delta: i64,
    has_modified: bool,
    modified_delta: i64,
) {
    if has_expires {
        plan.micros = expires_freshness(expires_delta);
    } else if plan.consider_modified && has_modified {
        let result = modified_freshness(modified_delta);
        if result.valid {
            plan.micros = result.micros;
        }
    } else if implicitly_fresh(code) {
        plan.micros = i64::MAX;
        plan.stale_seconds = 0;
    }
}

// Error values preserve ParseVersion's diagnostic sites.
fn parse_version(line: &[u8]) -> ffi::Version {
    let bad = |error| ffi::Version { major: 0, minor: 0, error };
    if line.len() < 4 || !line[..4].eq_ignore_ascii_case(b"http") {
        return bad(1);
    }
    if line.get(4) != Some(&b'/') {
        return bad(2);
    }
    let Some(dot) = line[4..].iter().position(|&b| b == b'.').map(|i| i + 4) else {
        return bad(3);
    };
    if dot + 1 == line.len() {
        return bad(3);
    }
    // In the C++ implementation the first digit is taken after '/', not
    // necessarily immediately before the dot.
    let (a, b) = (line[5], line[dot + 1]);
    if !a.is_ascii_digit() || !b.is_ascii_digit() {
        return bad(4);
    }
    ffi::Version { major: u16::from(a - b'0'), minor: u16::from(b - b'0'), error: 0 }
}

fn normalize_version(major: u16, minor: u16, has_headers: bool) -> ffi::Version {
    let (major, minor) = if (major, minor) == (0, 9) && !has_headers {
        (0, 9)
    } else if (major, minor) == (2, 0) {
        (2, 0)
    } else if (major, minor) >= (1, 1) {
        (1, 1)
    } else {
        (1, 0)
    };
    ffi::Version { major, minor, error: 0 }
}

fn parse_status(input: &[u8]) -> ffi::Status {
    let mut status = input;
    while status.first() == Some(&b' ') {
        status = &status[1..];
    }
    let n = status.iter().take_while(|c| c.is_ascii_digit()).count();
    if n == 0 {
        return ffi::Status {
            suffix: b" 200".to_vec(),
            code: 200,
            missing: true,
            text_has_null: false,
        };
    }
    let code = status[..n]
        .iter()
        .fold(0i32, |v, &c| v.saturating_mul(10).saturating_add(i32::from(c - b'0')));
    let mut suffix = Vec::with_capacity(status.len() + 1);
    suffix.push(b' ');
    suffix.extend_from_slice(&status[..n]);
    let mut text = &status[n..];
    while text.first() == Some(&b' ') {
        text = &text[1..];
    }
    while text.last() == Some(&b' ') {
        text = &text[..text.len() - 1];
    }
    if !text.is_empty() {
        suffix.push(b' ');
        suffix.extend_from_slice(text);
    }
    ffi::Status { suffix, code, missing: false, text_has_null: text.contains(&0) }
}

// Shared field parser is also used by HttpUtil and the builder. Ranges returned
// by next_header and next_value are relative to the supplied slice.
fn append_header_values(
    result: &mut Vec<ffi::Header>,
    raw: &[u8],
    name_begin: usize,
    name_end: usize,
    values_begin: usize,
    values_end: usize,
) {
    if values_begin == values_end || crate::http_fields::non_coalescing(&raw[name_begin..name_end])
    {
        result.push(ffi::Header {
            name_begin,
            name_end,
            value_begin: values_begin,
            value_end: values_end,
        });
        return;
    }
    let mut cursor = 0;
    let mut first = true;
    let values = &raw[values_begin..values_end];
    while let Some(value) = crate::http_fields::next_value(values, b',', false, &mut cursor) {
        result.push(ffi::Header {
            name_begin: if first { name_begin } else { values_end },
            name_end: if first { name_end } else { values_end },
            value_begin: values_begin + value.start,
            value_end: values_begin + value.end,
        });
        first = false;
    }
}

fn parse_headers(raw: &[u8], start: usize) -> Vec<ffi::Header> {
    let mut result = Vec::new();
    if start >= raw.len() {
        return result;
    }
    let mut cursor = 0;
    let headers = &raw[start..];
    while let Some((name, values)) = crate::http_fields::next_header(headers, b"\0", &mut cursor) {
        append_header_values(
            &mut result,
            raw,
            start + name.start,
            start + name.end,
            start + values.start,
            start + values.end,
        );
    }
    result
}

impl ffi::Header {
    fn is_continuation(&self) -> bool {
        self.name_begin == self.name_end
    }

    fn matches(&self, raw: &[u8], name: &[u8]) -> bool {
        !self.is_continuation() && raw[self.name_begin..self.name_end].eq_ignore_ascii_case(name)
    }
}

// Header names and values are byte strings, including non-UTF-8 values.
// A parsed line can cover multiple comma-separated index entries.
fn lines(headers: &[ffi::Header]) -> impl Iterator<Item = ffi::Header> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let mut line = *headers.get(at)?;
        at = next_line(headers, at, &mut line);
        Some(line)
    })
}

const COOKIES: &[&[u8]] = &[b"set-cookie", b"set-cookie2", b"clear-site-data"];
const CHALLENGES: &[&[u8]] = &[b"www-authenticate", b"proxy-authenticate"];
const HOP_BY_HOP: &[&[u8]] = &[
    b"connection",
    b"proxy-connection",
    b"keep-alive",
    b"trailer",
    b"transfer-encoding",
    b"upgrade",
];

fn cookie_response_header(name: &[u8]) -> bool {
    COOKIES.iter().any(|candidate| name.eq_ignore_ascii_case(candidate))
}

fn can_update(lower: &[u8]) -> bool {
    !HOP_BY_HOP.contains(&lower)
        && !CHALLENGES.contains(&lower)
        && !matches!(lower, b"proxy-authorization" | b"te" | b"content-location" | b"content-md5"
            | b"etag" | b"content-encoding" | b"content-range" | b"content-type" | b"content-length"
            | b"x-frame-options" | b"x-xss-protection")
        && !lower.starts_with(b"x-content-")
        && !lower.starts_with(b"x-webkit-")
}

fn status_line(raw: &[u8]) -> &[u8] {
    raw.split(|&c| c == 0).next().unwrap_or_default()
}

fn with_status(status: &[u8], capacity: usize) -> Vec<u8> {
    let mut output = Vec::with_capacity(capacity);
    output.extend_from_slice(status);
    output.push(0);
    output
}

fn copy_line(output: &mut Vec<u8>, raw: &[u8], line: ffi::Header) {
    output.extend_from_slice(&raw[line.name_begin..line.value_end]);
    output.push(0);
}

fn write_field(output: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    output.extend_from_slice(name);
    output.extend_from_slice(b": ");
    output.extend_from_slice(value);
    output.push(0);
}

fn retain_lines(
    mut output: Vec<u8>,
    raw: &[u8],
    headers: &[ffi::Header],
    mut keep: impl FnMut(&[u8]) -> bool,
) -> Vec<u8> {
    for line in lines(headers) {
        if keep(&raw[line.name_begin..line.name_end]) {
            copy_line(&mut output, raw, line);
        }
    }
    output.push(0);
    output
}

// Lookup keys borrow lower-case names directly. Fold mixed-case names in
// reusable storage, keeping the common short fields on the stack.
fn folded<'a>(name: &'a [u8], short: &'a mut [u8; 32], long: &'a mut Vec<u8>) -> &'a [u8] {
    if !name.iter().any(u8::is_ascii_uppercase) {
        return name;
    }
    let dest = if name.len() <= short.len() {
        &mut short[..name.len()]
    } else {
        long.resize(name.len(), 0);
        long.as_mut_slice()
    };
    dest.copy_from_slice(name);
    dest.make_ascii_lowercase();
    dest
}

// RFC 2616 cache revalidation. Accepted replacement lines precede all
// surviving original lines. Repeated replacements remain separate.
fn update_headers(
    raw: &[u8],
    headers: &[ffi::Header],
    fresh: &[u8],
    replacements: &[ffi::Header],
) -> Vec<u8> {
    let mut output = with_status(status_line(raw), raw.len());
    let mut updated = std::collections::BTreeSet::new();
    for line in lines(replacements) {
        let name = fresh[line.name_begin..line.name_end].to_ascii_lowercase();
        if can_update(&name) {
            updated.insert(name);
            copy_line(&mut output, fresh, line);
        }
    }
    let (mut short, mut long) = ([0; 32], Vec::new());
    retain_lines(output, raw, headers, |name| {
        !updated.contains(folded(name, &mut short, &mut long))
    })
}

fn replace_status(raw: &[u8], headers: &[ffi::Header], status: &[u8]) -> Vec<u8> {
    retain_lines(with_status(status, raw.len()), raw, headers, |_| true)
}

fn remove_headers(
    raw: &[u8],
    headers: &[ffi::Header],
    names: &cxx::CxxVector<cxx::CxxString>,
) -> Vec<u8> {
    let removed: std::collections::BTreeSet<_> =
        names.iter().map(|name| name.as_bytes().to_ascii_lowercase()).collect();
    let (mut short, mut long) = ([0; 32], Vec::new());
    retain_lines(with_status(status_line(raw), raw.len()), raw, headers, |name| {
        !removed.contains(folded(name, &mut short, &mut long))
    })
}

fn edit_header(
    raw: &[u8],
    headers: &[ffi::Header],
    operation: ffi::Edit,
    name: &[u8],
    value: &[u8],
) -> Vec<u8> {
    // Append preserves even malformed, unindexed lines. Removing a specific
    // value reformats every remaining line with a single space after ':'.
    let mut output = if operation == ffi::Edit::Append {
        raw[..raw.len().saturating_sub(1)].to_vec()
    } else {
        let mut out = with_status(status_line(raw), raw.len());
        for line in lines(headers) {
            let field = &raw[line.name_begin..line.name_end];
            let old = &raw[line.value_begin..line.value_end];
            let same = field.eq_ignore_ascii_case(name);
            if operation == ffi::Edit::RemoveLine {
                if !same || old != value {
                    write_field(&mut out, field, old);
                }
            } else if !same {
                copy_line(&mut out, raw, line);
            }
        }
        out
    };
    if matches!(operation, ffi::Edit::Append | ffi::Edit::Set) {
        write_field(&mut output, name, value);
    }
    output.push(0);
    output
}

fn serialize(raw: &[u8], headers: &[ffi::Header], options: i32) -> Vec<u8> {
    let mut transient = std::collections::BTreeSet::new();
    if options & 8 != 0 {
        for_each_value(raw, headers, b"cache-control", |value| {
            // Preserve the case-sensitive prefix and reject unclosed quotes.
            if let Some(fields) =
                value.strip_prefix(b"no-cache=\"").and_then(|v| v.strip_suffix(b"\""))
            {
                for item in fields.split(|&b| b == b',').map(super::http_fields::trim_lws) {
                    if !item.is_empty() {
                        transient.insert(item.to_ascii_lowercase());
                    }
                }
            }
            true
        });
    }
    let (mut short, mut long) = ([0; 32], Vec::new());
    retain_lines(with_status(status_line(raw), raw.len()), raw, headers, |field| {
        let name = folded(field, &mut short, &mut long);
        // PERSIST_SANS_RANGES (16) historically inserts "Content-Range" into
        // a case-sensitive set queried with lower-case names. Preserve those
        // on-disk bytes. An explicit no-cache list can still exclude the field.
        !(options & 1 != 0 && COOKIES.contains(&name)
            || options & 2 != 0 && CHALLENGES.contains(&name)
            || options & 4 != 0 && HOP_BY_HOP.contains(&name)
            || options & 32 != 0 && name == b"strict-transport-security"
            || transient.contains(name))
    })
}

fn same_headers(left: &[ffi::Header], right: &[ffi::Header]) -> bool {
    left == right
}

fn find_header(raw: &[u8], headers: &[ffi::Header], from: usize, name: &[u8]) -> usize {
    headers
        .get(from..)
        .and_then(|tail| tail.iter().position(|h| h.matches(raw, name)))
        .map_or(usize::MAX, |position| from + position)
}

// Keep intervening commas and whitespace in a line. Each subsequent value
// shares the original line's name, represented by an empty name range.
fn next_line(headers: &[ffi::Header], from: usize, line: &mut ffi::Header) -> usize {
    let Some(first) = headers.get(from) else {
        return usize::MAX;
    };
    *line = *first;
    let mut next = from + 1;
    while let Some(h) = headers.get(next).filter(|h| h.is_continuation()) {
        line.value_end = h.value_end;
        next += 1;
    }
    next
}

fn next_entry(
    raw: &[u8],
    headers: &[ffi::Header],
    from: usize,
    name: &[u8],
    entry: &mut ffi::Header,
) -> usize {
    // EnumerateHeader's cursor already identifies a matching continuation.
    // Only search by name when entering a new line.
    let index = if from != 0 && headers.get(from).is_some_and(ffi::Header::is_continuation) {
        from
    } else {
        find_header(raw, headers, from, name)
    };
    let Some(h) = headers.get(index) else {
        return usize::MAX;
    };
    *entry = *h;
    index + 1
}

fn normalized(raw: &[u8], headers: &[ffi::Header], name: &[u8]) -> ffi::Normalized {
    let mut result = ffi::Normalized { found: false, bytes: Vec::new() };
    let mut from = 0;
    loop {
        let index = find_header(raw, headers, from, name);
        let Some(mut line) = headers.get(index).copied() else {
            return result;
        };
        from = next_line(headers, index, &mut line);
        if result.found {
            result.bytes.extend_from_slice(b", ");
        }
        result.found = true;
        result.bytes.extend_from_slice(&raw[line.value_begin..line.value_end]);
    }
}

fn has_value(raw: &[u8], headers: &[ffi::Header], name: &[u8], value: &[u8]) -> bool {
    let mut found = false;
    for_each_value(raw, headers, name, |v| {
        found = v.eq_ignore_ascii_case(value);
        !found
    });
    found
}

// Time differences are observed via base::Time in C++. Age is a parsed u32
// seconds value and therefore finite. A TimeDelta operand that is infinity
// overrides a finite left operand; ordinary addition is saturating.
fn corrected_initial_age(response_minus_date: i64, age: i64, response_delay: i64) -> i64 {
    let corrected = if response_delay == i64::MAX || response_delay == i64::MIN {
        response_delay
    } else {
        age.saturating_add(response_delay)
    };
    0.max(response_minus_date).max(corrected)
}
fn expires_freshness(expires_minus_date: i64) -> i64 {
    expires_minus_date.max(0)
}
fn modified_freshness(date_minus_modified: i64) -> ffi::Heuristic {
    if date_minus_modified < 0 {
        ffi::Heuristic { valid: false, micros: 0 }
    } else {
        ffi::Heuristic { valid: true, micros: date_minus_modified / 10 }
    }
}

// Lifetime and staleness values produced by HttpResponseHeaders are
// non-negative. Saturation matches TimeDelta addition, including Max().
fn validation_type(freshness_us: i64, staleness_us: i64, age_us: i64) -> u8 {
    if freshness_us > age_us {
        0
    } else if freshness_us.saturating_add(staleness_us) > age_us {
        1
    } else {
        2
    }
}
fn use_last_modified_heuristic(status: i32, must_revalidate: bool) -> bool {
    !must_revalidate && matches!(status, 200 | 203 | 206)
}
fn implicitly_fresh(status: i32) -> bool {
    matches!(status, 300 | 301 | 308 | 410)
}

// EnumerateHeader emits the named field's first value, then its continuations,
// and repeats for each matching line. The ranges always point into raw.
fn for_each_value(
    raw: &[u8],
    headers: &[ffi::Header],
    name: &[u8],
    mut f: impl FnMut(&[u8]) -> bool,
) {
    let mut matched = false;
    for h in headers {
        if h.name_begin != h.name_end {
            matched = raw[h.name_begin..h.name_end].eq_ignore_ascii_case(name);
        }
        if matched && !f(&raw[h.value_begin..h.value_end]) {
            break;
        }
    }
}

fn parse_seconds(value: &[u8], finite_max: i64) -> ffi::Seconds {
    let first = value.iter().position(|&b| b != b' ').unwrap_or(value.len());
    let last = value.iter().rposition(|&b| b != b' ').map_or(first, |i| i + 1);
    let v = &value[first..last];
    if v.is_empty() || !v.iter().all(u8::is_ascii_digit) {
        return ffi::Seconds { valid: false, seconds: 0 };
    }
    let seconds = v
        .iter()
        .fold(0i64, |n, &c| n.saturating_mul(10).saturating_add(i64::from(c - b'0')))
        .min(finite_max);
    ffi::Seconds { valid: true, seconds }
}

fn is_keep_alive(raw: &[u8], headers: &[ffi::Header], major: u16, minor: u16) -> bool {
    if (major, minor) < (1, 0) {
        return false;
    }
    for name in [b"connection".as_slice(), b"proxy-connection"] {
        let mut answer = None;
        for_each_value(raw, headers, name, |v| {
            if v.eq_ignore_ascii_case(b"keep-alive") {
                answer = Some(true);
                false
            } else if v.eq_ignore_ascii_case(b"close") {
                answer = Some(false);
                false
            } else {
                true
            }
        });
        if let Some(answer) = answer {
            return answer;
        }
    }
    (major, minor) != (1, 0)
}

fn cache_control(raw: &[u8], headers: &[ffi::Header], finite_max: i64) -> ffi::CacheControl {
    let mut result = ffi::CacheControl {
        restricted: false,
        immutable: false,
        must_revalidate: false,
        has_max_age: false,
        max_age: 0,
        has_stale: false,
        stale: 0,
    };
    for_each_value(raw, headers, b"cache-control", |v| {
        if v.eq_ignore_ascii_case(b"no-cache") || v.eq_ignore_ascii_case(b"no-store") {
            result.restricted = true;
        }
        if v.eq_ignore_ascii_case(b"immutable") {
            result.immutable = true;
        } else if v.eq_ignore_ascii_case(b"must-revalidate") {
            result.must_revalidate = true;
        } else if !result.has_max_age && v.len() >= 8 && v[..8].eq_ignore_ascii_case(b"max-age=") {
            let parsed = parse_seconds(&v[8..], finite_max);
            if parsed.valid {
                result.has_max_age = true;
                result.max_age = parsed.seconds;
            }
        } else if !result.has_stale
            && v.len() >= 23
            && v[..23].eq_ignore_ascii_case(b"stale-while-revalidate=")
        {
            let parsed = parse_seconds(&v[23..], finite_max);
            if parsed.valid {
                result.has_stale = true;
                result.stale = parsed.seconds;
            }
        }
        true
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_status_and_terminate_incomplete_input() {
        cxx::let_cxx_string!(output = "discard old bytes");
        for (raw, expected) in [
            (b"".as_slice(), b"HTTP/1.0 200 OK\0\0".as_slice()),
            (b"HTTP/0.9", b"HTTP/0.9 200 OK\0\0"),
            (b"HTTP/0.9\0X: y", b"HTTP/1.0 200 OK\0X: y\0\0"),
            (b"HTTP/2.0 204\0", b"HTTP/2.0 204\0\0"),
            (b"HTTP/2.0 204\0\0", b"HTTP/2.0 204\0\0"),
            (b"HTTP/1.1  200   fine \0Y: z\0", b"HTTP/1.1 200 fine\0Y: z\0\0"),
            (b"HTTP/1.1 xx\0\0X: y\0\0", b"HTTP/1.1 200\0\0X: y\0\0"),
        ] {
            let parsed = parse_response(raw, output.as_mut());
            assert_eq!(output.as_bytes(), expected);
            assert_eq!(parsed.fields.len(), usize::from(expected.contains(&b':')));
        }
    }

    #[test]
    fn build_indexes_match_raw_parse_for_whitespace_and_quoted_commas() {
        let fields = [
            ffi::Field { name: b"Empty", value: b" \t" },
            ffi::Field { name: b"Set-Cookie", value: b"\tx=1, y=2  " },
            ffi::Field { name: b"Other", value: b"a , \"b,c\", \xff" },
        ];
        let expected =
            b"HTTP/2.0 201 OK\0Empty: \t\0Set-Cookie:\tx=1, y=2  \0Other:a , \"b,c\", \xff\0\0";
        let mut output = vec![0; expected.len()];
        let built = build_response(&mut output, 2, 0, b" 201 OK", &fields);
        assert_eq!(output, expected);
        assert!(same_headers(&built, &parse_headers(expected, 16)));
        assert_eq!(built.len(), 5);
        assert_eq!(status_text(expected), b"OK");
        assert!(status_text(b"HTTP/1.1 204\0\0").is_empty());
    }

    #[test]
    fn numeric_fields_keep_separate_overflow_and_sign_rules() {
        for (input, age, numeric) in [
            ("0", 0, 0),
            ("-000", -1, 0),
            ("+1", -1, -1),
            ("-1", -1, -1),
            ("00007", 7, 7),
            ("4294967296", i64::from(u32::MAX), 4294967296),
            ("9223372036854775807", i64::from(u32::MAX), i64::MAX),
            ("9223372036854775808", i64::from(u32::MAX), -1),
            ("92233720368547758080x", -1, -1),
        ] {
            let text = format!("Age: {input}\0Age: 2\0\0");
            let raw = text.as_bytes();
            let h = parse_headers(raw, 0);
            assert_eq!(age_seconds(raw, &h), age, "{input}");
            assert_eq!(integer_value(raw, &h, b"age"), numeric, "{input}");
        }
    }

    #[test]
    fn first_nonempty_redirect_preserves_opaque_high_bytes() {
        let raw = b"Location: \0Location: /%\x80\xff%ff\0Location: /later\0\0";
        let fields = parse_headers(raw, 0);
        for code in 299..310 {
            let result = redirect_location(raw, &fields, code, true);
            assert_eq!(result.found, matches!(code, 301 | 302 | 303 | 307 | 308));
            if result.found {
                assert_eq!(result.bytes, b"/%%80%FF%ff");
            }
        }
        let result = redirect_location(raw, &fields, 307, false);
        assert!(result.found && result.bytes.is_empty());
    }

    #[test]
    fn cache_decisions_preserve_precedence_and_implicit_freshness() {
        let raw =
            b"Cache-Control: immutable, max-age=5, stale-while-revalidate=8\0Pragma: no-cache\0\0";
        let explicit = freshness(raw, &parse_headers(raw, 0), 200, 999);
        assert!(explicit.check_immutable && !explicit.lookup_dates);
        assert_eq!((explicit.micros, explicit.stale_seconds), (5_000_000, 8));
        let raw = b"Cache-Control: stale-while-revalidate=8\0\0";
        let fields = parse_headers(raw, 0);
        for code in [200, 203, 206, 300, 301, 302, 307, 308, 410] {
            let mut plan = freshness(raw, &fields, code, 999);
            assert!(plan.lookup_dates);
            apply_dates(&mut plan, code, false, 0, true, 123);
            match code {
                200 | 203 | 206 => assert_eq!((plan.micros, plan.stale_seconds), (12, 8)),
                300 | 301 | 308 | 410 => {
                    assert_eq!((plan.micros, plan.stale_seconds), (i64::MAX, 0))
                }
                _ => assert_eq!((plan.micros, plan.stale_seconds), (0, 8)),
            }
            let mut plan = freshness(raw, &fields, code, 999);
            apply_dates(&mut plan, code, true, -1, true, 123);
            assert_eq!((plan.micros, plan.stale_seconds), (0, 8));
        }
    }

    #[test]
    fn update_keeps_repeated_fresh_fields_and_protected_cached_fields() {
        let cached =
            b"HTTP/1.1 200 OK\0X: old\0etag: original\0X-WebKit-Test: old\0Y:\t\xff, z\0\0";
        let fresh = b"HTTP/1.1 304 Not Modified\0x: a, \"b,c\"\0X: d\0ETag: changed\0X-WEBKIT-Test: new\0\0";
        let merged =
            update_headers(cached, &parse_headers(cached, 16), fresh, &parse_headers(fresh, 26));
        assert_eq!(merged, b"HTTP/1.1 200 OK\0x: a, \"b,c\"\0X: d\0etag: original\0X-WebKit-Test: old\0Y:\t\xff, z\0\0");
    }

    #[test]
    fn edit_preserves_whole_lines_and_compares_values_exactly() {
        let raw = b"status\0bad\0A:\tx, y  \0a: X, Y\0B:\t\xff\0\0";
        let fields = parse_headers(raw, 7);
        assert_eq!(edit_header(raw, &fields, ffi::Edit::RemoveLine, b"a", b"x, y"),
                   b"status\0a: X, Y\0B: \xff\0\0");
        assert_eq!(edit_header(raw, &fields, ffi::Edit::Set, b"a", b"\xfe"),
                   b"status\0B:\t\xff\0a: \xfe\0\0");
        assert_eq!(edit_header(raw, &fields, ffi::Edit::Remove, b"B", b""),
                   b"status\0A:\tx, y\0a: X, Y\0\0");
        assert_eq!(edit_header(raw, &fields, ffi::Edit::Append, b"C", b""),
                   b"status\0bad\0A:\tx, y  \0a: X, Y\0B:\t\xff\0C: \0\0");
        assert_eq!(replace_status(raw, &fields, b"new"),
                   b"new\0A:\tx, y\0a: X, Y\0B:\t\xff\0\0");
    }

    #[test]
    fn cache_directive_filter_is_case_sensitive_and_requires_a_final_quote() {
        let raw = b"status\0Cache-Control: no-cache=\" X, \tY, ,Z\", No-Cache=\"A\"\0Cache-Control: no-cache=\"B\0X: 1\0y: 2\0Z: 3\0A: 4\0B: 5\0\0";
        assert_eq!(serialize(raw, &parse_headers(raw, 7), 8),
                   b"status\0Cache-Control: no-cache=\" X, \tY, ,Z\", No-Cache=\"A\"\0Cache-Control: no-cache=\"B\0A: 4\0B: 5\0\0");
    }

    #[test]
    fn persistence_flags_compose_and_preserve_legacy_range_bytes() {
        let status = b"HTTP/1.1 206 Partial Content\0";
        let cases: &[(i32, &[u8])] = &[
            (1, b"Set-Cookie: x=1,y=2\0"),
            (1, b"clear-SITE-data: x\0"),
            (2, b"WWW-Authenticate: a,b\0"),
            (2, b"Proxy-Authenticate: b\0"),
            (4, b"Transfer-Encoding: chunked\0"),
            (4, b"Upgrade: test\0"),
            (0, b"Cache-Control: public, no-cache=\"A, B\"\0"),
            (8, b"a: first\0"),
            (8, b"B: second\0"),
            (0, b"Content-Range: bytes 0-1/2\0"),
            (32, b"Strict-Transport-Security: max-age=42\0"),
            (0, b"Other: \x80\0"),
        ];
        let mut raw = status.to_vec();
        for &(_, line) in cases {
            raw.extend_from_slice(line);
        }
        raw.push(0);
        let fields = parse_headers(&raw, status.len());
        for options in 0..64 {
            let mut expected = status.to_vec();
            for &(mask, line) in cases {
                if options & mask == 0 {
                    expected.extend_from_slice(line);
                }
            }
            expected.push(0);
            assert_eq!(serialize(&raw, &fields, options), expected, "options {options}");
        }
    }

    #[test]
    fn line_and_entry_cursors_keep_original_value_ranges() {
        let raw = b"X:  a , \"b,c\",  \0Y: z\0x: \0X: last\0\0";
        let fields = parse_headers(raw, 0);
        let mut h = fields[0];
        assert_eq!(next_line(&fields, 0, &mut h), 3);
        assert_eq!(&raw[h.value_begin..h.value_end], b"a , \"b,c\",");
        let mut pos = 0;
        for expected in [b"a".as_slice(), b"\"b,c\"", b"", b"", b"last"] {
            pos = next_entry(raw, &fields, pos, b"x", &mut h);
            assert_ne!(pos, usize::MAX);
            assert_eq!(&raw[h.value_begin..h.value_end], expected);
        }
        assert_eq!(next_entry(raw, &fields, pos, b"x", &mut h), usize::MAX);
        assert_eq!(next_line(&fields, usize::MAX, &mut h), usize::MAX);
        assert_eq!(find_header(raw, &fields, usize::MAX, b"x"), usize::MAX);
        let result = normalized(raw, &fields, b"X");
        assert!(result.found);
        assert_eq!(result.bytes, b"a , \"b,c\",, , last");
        assert!(!normalized(raw, &fields, b"none").found);
        assert!(has_value(raw, &fields, b"x", b"LAST"));
        assert!(!has_value(raw, &fields, b"y", b"last"));
        assert!(!has_value(raw, &fields, b"x", b"b"));
    }

    #[test]
    fn versions() {
        for (s, major, minor, err) in [
            (b"HTTP/1.1".as_slice(), 1, 1, 0),
            (b"http/123.45", 1, 4, 0),
            (b"HTTP/.1", 0, 0, 4),
            (b"HTTP/1.", 0, 0, 3),
            (b"xyz", 0, 0, 1),
            (b"HTTPx", 0, 0, 2),
        ] {
            let v = parse_version(s);
            assert_eq!((v.major, v.minor, v.error), (major, minor, err));
        }
    }
    #[test]
    fn version_clamping() {
        for (v, has, expected) in [
            ((0, 9), false, (0, 9)),
            ((0, 9), true, (1, 0)),
            ((2, 0), true, (2, 0)),
            ((2, 1), false, (1, 1)),
            ((0, 0), false, (1, 0)),
        ] {
            let n = normalize_version(v.0, v.1, has);
            assert_eq!((n.major, n.minor), expected);
        }
    }
    #[test]
    fn status_normalization() {
        for (s, suffix, code) in [
            (b"  00042  text \t  ".as_slice(), b" 00042 text \t".as_slice(), 42),
            (b"\t200 OK", b" 200", 200),
            (b"99999999999999999999 ok", b" 99999999999999999999 ok", i32::MAX),
        ] {
            let v = parse_status(s);
            assert_eq!(v.suffix, suffix);
            assert_eq!(v.code, code);
        }
        assert!(parse_status(b"200 hi\0x").text_has_null);
    }
    #[test]
    fn offsets_quotes_and_empty_values() {
        let raw =
            b"X: a, \"b,\\\"c\",, z\0Set-Cookie: x=1, y=2\0 bad: x\0bad@name: x\0\0Last: ok\0";
        let h = parse_headers(raw, 0);
        let values: Vec<&[u8]> = h.iter().map(|x| &raw[x.value_begin..x.value_end]).collect();
        assert_eq!(
            values,
            vec![
                b"a".as_slice(),
                b"\"b,\\\"c\"",
                b"",
                b"z",
                b"x=1, y=2",
                b"ok"
            ]
        );
        assert_eq!(h[1].name_begin, h[1].name_end);
        assert_ne!(h[4].name_begin, h[4].name_end);
    }
    #[test]
    fn invalid_lines_noncoalescing_and_unterminated_quotes() {
        let raw = b"prefix\0 A: bad\0: bad\0A @: bad\0A \t: \t\0\
                    Location: a,b\0X: a,\"unfinished,x\0Y: ,\0Z: \xff\0\0";
        let h = parse_headers(raw, 7);
        let names: Vec<&[u8]> = h
            .iter()
            .filter(|h| h.name_begin != h.name_end)
            .map(|h| &raw[h.name_begin..h.name_end])
            .collect();
        assert_eq!(names, vec![b"A".as_slice(), b"Location", b"X", b"Y", b"Z"]);
        let values: Vec<&[u8]> = h.iter().map(|h| &raw[h.value_begin..h.value_end]).collect();
        assert_eq!(
            values,
            vec![
                b"".as_slice(),
                b"a,b",
                b"a",
                b"\"unfinished,x",
                b"",
                b"",
                b"\xff"
            ]
        );
        assert!(parse_headers(raw, raw.len()).is_empty());
    }

    #[test]
    fn seconds_require_ascii_digits_and_clamp() {
        for (v, valid, expected) in [
            (b"  00  ".as_slice(), true, 0),
            (b"999999999999999999999", true, 500),
            (b"1\t", false, 0),
            (b"  ", false, 0),
            (b"+1", false, 0),
            (b"\xff", false, 0),
        ] {
            let result = parse_seconds(v, 500);
            assert_eq!((result.valid, result.seconds), (valid, expected));
        }
    }
    #[test]
    fn reuse_precedence_and_version_defaults() {
        let raw = b"Proxy-Connection: keep-alive\0Connection: other, close, keep-alive\0\0";
        let h = parse_headers(raw, 0);
        assert!(!is_keep_alive(raw, &h, 1, 1));
        assert!(!is_keep_alive(raw, &h, 0, 9));
        let raw = b"Connection: unknown\0Proxy-Connection: Keep-Alive\0\0";
        let h = parse_headers(raw, 0);
        assert!(is_keep_alive(raw, &h, 1, 0));
        assert!(!is_keep_alive(b"", &[], 1, 0));
        assert!(is_keep_alive(b"", &[], 1, 1));
    }
    #[test]
    fn cache_directives_first_valid_value_and_restrictions() {
        let raw = b"Cache-Control: max-age=nope, max-age= 30, max-age=40, stale-while-revalidate=90\0cache-control: no-cache=field, Immutable, must-revalidate, NO-STORE\0\0";
        let h = parse_headers(raw, 0);
        let c = cache_control(raw, &h, 60);
        assert!(c.restricted && c.immutable && c.must_revalidate);
        assert_eq!((c.has_max_age, c.max_age), (true, 30));
        assert_eq!((c.has_stale, c.stale), (true, 60));
        let raw = b"Cache-Control: no-cache=field, no-store=1\0";
        let h = parse_headers(raw, 0);
        assert!(!cache_control(raw, &h, 60).restricted);
    }

    #[test]
    fn freshness_policy_boundaries() {
        assert_eq!(validation_type(100, 50, 99), 0);
        assert_eq!(validation_type(100, 50, 100), 1);
        assert_eq!(validation_type(100, 50, 150), 2);
        assert_eq!(validation_type(i64::MAX - 2, 10, i64::MAX - 1), 1);
        assert_eq!(validation_type(i64::MAX, 1, i64::MAX), 2);
        assert!(use_last_modified_heuristic(206, false));
        assert!(!use_last_modified_heuristic(206, true));
        assert!(!use_last_modified_heuristic(301, false));
        assert!(implicitly_fresh(308));
        assert!(!implicitly_fresh(302));
    }
    #[test]
    fn observed_time_arithmetic_saturates_like_base() {
        assert_eq!(corrected_initial_age(-10, 5, 3), 8);
        assert_eq!(corrected_initial_age(100, 5, -300), 100);
        assert_eq!(corrected_initial_age(-1, 5, i64::MIN), 0);
        assert_eq!(corrected_initial_age(0, 5, i64::MAX), i64::MAX);
        assert_eq!(corrected_initial_age(0, 5, i64::MAX - 1), i64::MAX);
        assert_eq!(expires_freshness(i64::MIN), 0);
        assert_eq!(expires_freshness(i64::MAX), i64::MAX);
        assert!(!modified_freshness(-1).valid);
        assert_eq!(modified_freshness(99).micros, 9);
        assert_eq!(modified_freshness(i64::MAX).micros, i64::MAX / 10);
    }
}
