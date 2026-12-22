// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::url_policy")]
mod ffi {
    struct QueryPair {
        key_len: usize,
        value_begin: usize,
        value_len: usize,
        consumed: usize,
    }

    struct QueryMatch {
        found: bool,
        begin: usize,
        len: usize,
    }

    extern "Rust" {
        fn append_query_parameter(query: &[u8], name: &[u8], value: &[u8]) -> Vec<u8>;
        fn replace_query_parameter(query: &[u8], name: &[u8], value: &[u8], keep: bool) -> Vec<u8>;
        fn next_query_pair(query: &[u8]) -> QueryPair;
        fn find_query_value(query: &[u8], key: &[u8]) -> QueryMatch;
        fn format_host_and_port(host: &[u8], port: i32) -> Vec<u8>;
        fn format_host_and_text_port(host: &[u8], port: &[u8]) -> Vec<u8>;
        fn trimmed_host_len(host: &[u8]) -> usize;
        fn superdomain_begin(domain: &[u8]) -> usize;
        fn is_subdomain_of(subdomain: &[u8], superdomain: &[u8]) -> bool;
        fn bracket_host_with_colon(host: &[u8]) -> Vec<u8>;
        fn is_canonicalized_host_compliant(host: &[u8]) -> bool;
        fn is_google_host(host: &[u8]) -> bool;
        fn is_google_host_with_alpn_h3(host: &[u8]) -> bool;
        fn is_local_hostname(host: &[u8]) -> bool;
        fn replace_form_pluses(input: &[u8]) -> Vec<u8>;
    }
}

// The first ampersand terminates the pair. Only the first equals sign in
// that pair separates the key and value.
fn next_query_pair(query: &[u8]) -> ffi::QueryPair {
    let key_len = query.iter().position(|&b| matches!(b, b'&' | b'=')).unwrap_or(query.len());
    let value_begin = key_len + (query.get(key_len) == Some(&b'=')) as usize;
    let value = &query[value_begin..];
    let value_len = value.iter().position(|&b| b == b'&').unwrap_or(value.len());
    let pair_end = value_begin + value_len;
    ffi::QueryPair {
        key_len,
        value_begin,
        value_len,
        consumed: pair_end + (pair_end < query.len()) as usize,
    }
}

fn find_query_value(mut query: &[u8], key: &[u8]) -> ffi::QueryMatch {
    let mut offset = 0;
    while !query.is_empty() {
        let pair = next_query_pair(query);
        if &query[..pair.key_len] == key {
            return ffi::QueryMatch {
                found: true,
                begin: offset + pair.value_begin,
                len: pair.value_len,
            };
        }
        offset += pair.consumed;
        query = &query[pair.consumed..];
    }
    ffi::QueryMatch { found: false, begin: 0, len: 0 }
}

fn append_separator(output: &mut Vec<u8>) {
    if !output.is_empty() {
        output.push(b'&');
    }
}

fn append_pair(output: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    append_separator(output);
    output.extend_from_slice(name);
    output.push(b'=');
    output.extend_from_slice(value);
}

fn append_query_parameter(query: &[u8], name: &[u8], value: &[u8]) -> Vec<u8> {
    let mut output = query.to_vec();
    append_pair(&mut output, name, value);
    output
}

fn replace_query_parameter(mut query: &[u8], name: &[u8], value: &[u8], keep: bool) -> Vec<u8> {
    let mut output = Vec::new();
    let mut replaced = false;
    while !query.is_empty() {
        let pair = next_query_pair(query);
        if !replaced && &query[..pair.key_len] == name {
            replaced = true;
            if keep {
                append_pair(&mut output, name, value);
            }
        } else {
            // Copy through the value's end to retain an equals sign even
            // when the original value was empty.
            append_separator(&mut output);
            output.extend_from_slice(&query[..pair.value_begin + pair.value_len]);
        }
        query = &query[pair.consumed..];
    }
    if !replaced && keep {
        append_pair(&mut output, name, value);
    }
    output
}

fn format_host_and_port(host: &[u8], port: i32) -> Vec<u8> {
    format_host_and_text_port(host, port.to_string().as_bytes())
}

fn format_host_and_text_port(host: &[u8], port: &[u8]) -> Vec<u8> {
    // Match the native %s formatting, which stops at the first NUL.
    let mut output = host.split(|&b| b == 0).next().unwrap_or_default().to_vec();
    output.push(b':');
    output.extend_from_slice(port.split(|&b| b == 0).next().unwrap_or_default());
    output
}

fn trimmed_host_len(host: &[u8]) -> usize {
    host.len() - (host.len() > 1 && host.ends_with(b".")) as usize
}

fn superdomain_begin(domain: &[u8]) -> usize {
    domain.iter().position(|&b| b == b'.').map_or(domain.len(), |offset| offset + 1)
}

fn is_subdomain_of(subdomain: &[u8], superdomain: &[u8]) -> bool {
    subdomain
        .strip_suffix(superdomain)
        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with(b"."))
}

fn bracket_host_with_colon(host: &[u8]) -> Vec<u8> {
    if !host.contains(&b':') {
        return Vec::new();
    }
    let mut output = Vec::with_capacity(host.len() + 2);
    output.push(b'[');
    output.extend_from_slice(host);
    output.push(b']');
    output
}

fn is_canonicalized_host_compliant(host: &[u8]) -> bool {
    let labels = host.strip_suffix(b".").unwrap_or(host);
    if host.len() > 254 || labels.len() > 253 {
        return false;
    }

    let is_alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let mut labels = labels.rsplit(|&b| b == b'.');
    let last = labels.next().unwrap_or_default();
    if !last.first().copied().is_some_and(is_alphanumeric) {
        return false;
    }

    std::iter::once(last).chain(labels).all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.iter().all(|&b| is_alphanumeric(b) || matches!(b, b'-' | b'_'))
    })
}

fn is_google_host(host: &[u8]) -> bool {
    const SUFFIXES: &[&[u8]] = &[
        b".google.com",
        b".youtube.com",
        b".gmail.com",
        b".doubleclick.net",
        b".gstatic.com",
        b".googlevideo.com",
        b".googleusercontent.com",
        b".googlesyndication.com",
        b".google-analytics.com",
        b".googleadservices.com",
        b".googleapis.com",
        b".ytimg.com",
    ];
    SUFFIXES.iter().any(|suffix| host.ends_with(suffix))
}

fn is_google_host_with_alpn_h3(host: &[u8]) -> bool {
    host.eq_ignore_ascii_case(b"google.com") || host.eq_ignore_ascii_case(b"www.google.com")
}

fn is_local_hostname(host: &[u8]) -> bool {
    let host = host.strip_suffix(b".").unwrap_or(host);
    if host.eq_ignore_ascii_case(b"localhost") {
        return true;
    }
    const SUFFIX: &[u8] = b".localhost";
    host.len() >= SUFFIX.len() && host[host.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX)
}

fn replace_form_pluses(input: &[u8]) -> Vec<u8> {
    input.iter().map(|&b| if b == b'+' { b' ' } else { b }).collect()
}
