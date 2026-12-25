// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::proxy_rules")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum RuleType {
        Empty,
        Single,
        PerScheme,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum ListId {
        None,
        Single,
        Http,
        Https,
        Ftp,
        Fallback,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum DefaultScheme {
        Http,
        Socks4,
    }

    struct ProxyEntry {
        list: ListId,
        default_scheme: DefaultScheme,
        offset: usize,
        length: usize,
    }

    struct ParsedRules {
        kind: RuleType,
        entries: Vec<ProxyEntry>,
    }

    #[derive(Clone, Copy, Default)]
    struct AvailableLists {
        http: bool,
        https: bool,
        ftp: bool,
        fallback: bool,
    }

    extern "Rust" {
        fn parse_proxy_rules(input: &[u8]) -> ParsedRules;
        fn select_proxy_list(scheme: &[u8], lists: AvailableLists) -> ListId;
    }
}

use ffi::{AvailableLists, DefaultScheme, ListId, ParsedRules, ProxyEntry, RuleType};

fn tokens(input: &[u8], delimiter: u8) -> impl Iterator<Item = &[u8]> {
    input.split(move |&byte| byte == delimiter).filter(|token| !token.is_empty())
}

fn trim_scheme(scheme: &[u8]) -> &[u8] {
    // Match base::kWhitespaceASCII, including vertical tab.
    fn is_whitespace(byte: u8) -> bool {
        matches!(byte, b'\t'..=b'\r' | b' ')
    }

    let start = scheme.iter().position(|&byte| !is_whitespace(byte));
    let end = scheme.iter().rposition(|&byte| !is_whitespace(byte));
    match (start, end) {
        (Some(start), Some(end)) => &scheme[start..=end],
        _ => &[],
    }
}

fn list_for_scheme(scheme: &[u8]) -> ListId {
    match scheme {
        b"http" => ListId::Http,
        b"https" => ListId::Https,
        b"ftp" => ListId::Ftp,
        _ => ListId::None,
    }
}

fn parse_proxy_rules(input: &[u8]) -> ParsedRules {
    let mut parsed = ParsedRules { kind: RuleType::Empty, entries: Vec::new() };
    for group in tokens(input, b';') {
        let mut fields = tokens(group, b'=');
        // Consume pairs within each group. Empty fields were dropped by the
        // tokenizer, and a single unpaired token can start a global list.
        while let Some(key) = fields.next() {
            let (list, uris) = if let Some(value) = fields.next() {
                parsed.kind = RuleType::PerScheme;
                let scheme = trim_scheme(key);
                let list =
                    if scheme == b"socks" { ListId::Fallback } else { list_for_scheme(scheme) };
                (list, value)
            } else if parsed.kind == RuleType::Empty {
                parsed.kind = RuleType::Single;
                (ListId::Single, key)
            } else {
                break;
            };

            if list != ListId::None {
                // The fallback key defaults to SOCKS4. Explicit URI schemes
                // are still interpreted by the existing proxy value parser.
                let default_scheme = if list == ListId::Fallback {
                    DefaultScheme::Socks4
                } else {
                    DefaultScheme::Http
                };
                for uri in tokens(uris, b',') {
                    // The proxy value parser reads these nonempty subslices
                    // from the original C++ buffer without copying the bytes.
                    parsed.entries.push(ProxyEntry {
                        list,
                        default_scheme,
                        offset: uri.as_ptr().addr() - input.as_ptr().addr(),
                        length: uri.len(),
                    });
                }
            }
            if list == ListId::Single {
                return parsed;
            }
        }
    }
    parsed
}

fn select_proxy_list(scheme: &[u8], lists: AvailableLists) -> ListId {
    let list = list_for_scheme(scheme);
    let has_list = match list {
        ListId::Http => lists.http,
        ListId::Https => lists.https,
        ListId::Ftp => lists.ftp,
        _ => false,
    };
    if has_list {
        return list;
    }
    if lists.fallback {
        return ListId::Fallback;
    }
    // RFC 6455 section 4.1.3 informs this order. The fallback list above
    // takes priority for WebSockets regardless of the proxy types it holds.
    if matches!(scheme, b"ws" | b"wss") {
        if lists.https {
            return ListId::Https;
        }
        if lists.http {
            return ListId::Http;
        }
    }
    ListId::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_byte_tokens_in_legacy_order() {
        let input = b";;\x0bhttp\r== first,,\xff\0 =socks=second=trailing;HTTP=skip;http=last";
        let parsed = parse_proxy_rules(input);
        assert_eq!(parsed.kind, RuleType::PerScheme);
        let entries: Vec<_> = parsed
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.list,
                    entry.default_scheme,
                    &input[entry.offset..entry.offset + entry.length],
                )
            })
            .collect();
        assert_eq!(
            entries,
            [
                (ListId::Http, DefaultScheme::Http, b" first".as_slice()),
                (ListId::Http, DefaultScheme::Http, b"\xff\0 ".as_slice()),
                (ListId::Fallback, DefaultScheme::Socks4, b"second".as_slice()),
                (ListId::Http, DefaultScheme::Http, b"last".as_slice()),
            ]
        );

        let parsed = parse_proxy_rules(b"=,;http=ignored");
        assert_eq!(parsed.kind, RuleType::Single);
        assert!(parsed.entries.is_empty());
        let parsed = parse_proxy_rules(b"HTTP=ignored;also-ignored");
        assert_eq!(parsed.kind, RuleType::PerScheme);
        assert!(parsed.entries.is_empty());
        assert_eq!(parse_proxy_rules(b";==;;").kind, RuleType::Empty);
    }

    #[test]
    fn selects_from_available_lists() {
        let mut lists = AvailableLists { http: true, https: true, ftp: true, fallback: true };
        assert_eq!(select_proxy_list(b"http", lists), ListId::Http);
        assert_eq!(select_proxy_list(b"ftp", lists), ListId::Ftp);
        assert_eq!(select_proxy_list(b"other", lists), ListId::Fallback);
        assert_eq!(select_proxy_list(b"ws", lists), ListId::Fallback);
        lists.fallback = false;
        assert_eq!(select_proxy_list(b"ws", lists), ListId::Https);
        assert_eq!(select_proxy_list(b"wss", lists), ListId::Https);
        assert_eq!(select_proxy_list(b"other", lists), ListId::None);
        lists.https = false;
        assert_eq!(select_proxy_list(b"wss", lists), ListId::Http);
        lists.http = false;
        assert_eq!(select_proxy_list(b"ws", lists), ListId::None);
    }
}
