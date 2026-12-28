// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::ops::Range;

#[cxx::bridge(namespace = "net::dns_hosts_text")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Kind {
        End,
        Address,
        CachedAddress,
        Host,
    }

    struct Token {
        kind: Kind,
        offset: usize,
        length: usize,
    }

    extern "Rust" {
        type Parser;
        fn new_parser(comma_whitespace: bool) -> Box<Parser>;
        fn advance(self: &mut Parser, text: &[u8]) -> Token;
        fn address_result(self: &mut Parser, text: &[u8], valid: bool);
    }
}

use ffi::{Kind, Token};

struct Parser {
    cursor: usize,
    comma_whitespace: bool,
    pending_address: Option<Range<usize>>,
    last_address: Option<Range<usize>>,
}

fn new_parser(comma_whitespace: bool) -> Box<Parser> {
    Box::new(Parser { cursor: 0, comma_whitespace, pending_address: None, last_address: None })
}

impl Parser {
    fn is_space(&self, byte: u8) -> bool {
        matches!(byte, b' ' | b'\t') || (self.comma_whitespace && byte == b',')
    }

    fn skip_rest_of_line(&mut self, text: &[u8]) {
        self.cursor += text[self.cursor..]
            .iter()
            .position(|&byte| byte == b'\n')
            .unwrap_or(text.len() - self.cursor);
    }

    fn advance(&mut self, text: &[u8]) -> Token {
        assert!(self.pending_address.is_none());
        let mut next_is_address = self.cursor == 0;
        while let Some(&byte) = text.get(self.cursor) {
            match byte {
                byte if self.is_space(byte) => self.cursor += 1,
                b'\n' | b'\r' => {
                    next_is_address = true;
                    self.cursor += 1;
                }
                b'#' => self.skip_rest_of_line(text),
                _ => {
                    let offset = self.cursor;
                    let length = text[offset..]
                        .iter()
                        .position(|&byte| {
                            self.is_space(byte) || matches!(byte, b'\n' | b'\r' | b'#')
                        })
                        .unwrap_or(text.len() - offset);
                    self.cursor += length;
                    let kind = if !next_is_address {
                        Kind::Host
                    } else {
                        let range = offset..self.cursor;
                        if self
                            .last_address
                            .as_ref()
                            .is_some_and(|last| text[last.clone()] == text[range.clone()])
                        {
                            Kind::CachedAddress
                        } else {
                            self.pending_address = Some(range);
                            Kind::Address
                        }
                    };
                    return Token { kind, offset, length };
                }
            }
        }
        Token { kind: Kind::End, offset: 0, length: 0 }
    }

    fn address_result(&mut self, text: &[u8], valid: bool) {
        let range = self.pending_address.take().expect("address result without address");
        if valid {
            self.last_address = Some(range);
        } else {
            // The native parser skips to LF on bad addresses, even if CR
            // would otherwise start a new line in a valid record.
            self.skip_rest_of_line(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_address_skips_cr_until_next_lf_and_keeps_previous_literal() {
        let text = b"127.0.0.1 old\r\nbad skipped\r127.0.0.1 also-skipped\n127.0.0.1 next";
        let mut parser = new_parser(false);
        assert_eq!(parser.advance(text).kind, Kind::Address);
        parser.address_result(text, true);
        assert_eq!(parser.advance(text).kind, Kind::Host);
        assert_eq!(parser.advance(text).kind, Kind::Address);
        parser.address_result(text, false);
        assert_eq!(parser.advance(text).kind, Kind::CachedAddress);
        let token = parser.advance(text);
        assert_eq!(token.kind, Kind::Host);
        assert_eq!(&text[token.offset..token.offset + token.length], b"next");
    }
}
