// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use super::{core, Services};

#[cxx::bridge(namespace = "net::proxy_list")]
mod ffi {
    // PAC elements and individual proxy URIs represent DIRECT or one server.
    struct ParsedEntry {
        has_server: bool,
        scheme: i32,
        host: Vec<u8>,
        port: u16,
    }

    struct RetryOrder {
        changed: bool,
        indices: Vec<usize>,
    }

    extern "Rust" {
        fn parse_list(input: &[u8], pac: bool, quic_enabled: bool, multi: bool)
            -> Vec<ParsedEntry>;
        fn retry_order(bad: &[u8], remove_bad: bool) -> RetryOrder;
        fn scheme_matches(schemes: &[i32], chain_ends: &[usize], allowed: i32) -> Vec<u8>;
    }
}

fn direct() -> ffi::ParsedEntry {
    ffi::ParsedEntry { has_server: false, scheme: 0, host: Vec::new(), port: 0 }
}

fn parse_list(input: &[u8], pac: bool, quic_enabled: bool, multi: bool) -> Vec<ffi::ParsedEntry> {
    let mut entries = Vec::new();
    for token in input.split(|&byte| byte == b';').filter(|token| !token.is_empty()) {
        let mut servers = if pac {
            core::chain_pac(token, &Services)
        } else {
            // ProxyList::Set uses HTTP by default and disallows explicit QUIC.
            core::chain_uri(token, core::HTTP, false, &Services)
        };
        if !core::valid_chain(&servers, quic_enabled, multi) {
            continue;
        }

        assert!(servers.len() <= 1);
        entries.push(match servers.pop() {
            Some(server) => ffi::ParsedEntry {
                has_server: true,
                scheme: server.scheme,
                host: server.host,
                port: server.port,
            },
            None => direct(),
        });
    }
    if pac && entries.is_empty() {
        entries.push(direct());
    }
    entries
}

fn retry_order(bad: &[u8], remove_bad: bool) -> ffi::RetryOrder {
    let Some(first_bad) = bad.iter().position(|&entry| entry != 0) else {
        return ffi::RetryOrder { changed: false, indices: Vec::new() };
    };
    if !remove_bad && bad[first_bad..].iter().all(|&entry| entry != 0) {
        return ffi::RetryOrder { changed: false, indices: Vec::new() };
    }

    let mut indices = Vec::with_capacity(bad.len());
    indices.extend(0..first_bad);
    indices.extend((first_bad..bad.len()).filter(|&index| bad[index] == 0));
    if !remove_bad {
        indices.extend((first_bad..bad.len()).filter(|&index| bad[index] != 0));
    }
    ffi::RetryOrder { changed: true, indices }
}

fn scheme_matches(schemes: &[i32], chain_ends: &[usize], allowed: i32) -> Vec<u8> {
    let mut start = 0;
    chain_ends
        .iter()
        .map(|&end| {
            let keep = schemes[start..end].iter().all(|&scheme| allowed & scheme != 0);
            start = end;
            u8::from(keep)
        })
        .collect()
}
