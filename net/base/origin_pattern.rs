// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::origin_pattern")]
mod ffi {
    extern "Rust" {
        fn ipv4_candidate(pattern: &[u8]) -> Vec<u8>;
        fn valid_wildcard_labels(pattern: &[u8], registry: &[u8]) -> bool;
    }
}

// Chromium's IP literal parser makes the final decision. A wildcard can
// match several components. Empty components and partial wildcards must
// remain in the candidate so they can be rejected by the parser.
fn ipv4_candidate(pattern: &[u8]) -> Vec<u8> {
    let mut fields = pattern.split(|&byte| byte == b'.');
    let mut candidate = Vec::with_capacity(pattern.len() + 6);
    for index in 0..4 {
        if index != 0 {
            candidate.push(b'.');
        }
        match fields.next() {
            Some(b"*") | None => candidate.push(b'0'),
            Some(field) => candidate.extend_from_slice(field),
        }
    }
    if fields.next().is_some() {
        return Vec::new();
    }
    candidate
}

// Only complete labels to the left of the registrable domain may be
// wildcards. The registry includes private and unknown suffixes.
fn valid_wildcard_labels(pattern: &[u8], registry: &[u8]) -> bool {
    if registry.is_empty() || registry.contains(&b'*') {
        return false;
    }
    let Some(prefix) = pattern.strip_suffix(registry) else {
        return false;
    };
    let mut labels = prefix.rsplit(|&byte| byte == b'.').filter(|label| !label.is_empty());
    let Some(owner) = labels.next() else { return false };
    if owner.contains(&b'*') {
        return false;
    }
    labels.all(|label| !label.contains(&b'*') || label == b"*")
}
