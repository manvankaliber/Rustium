// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::socks_handshake")]
mod ffi {
    struct Socks4Request {
        bytes: [u8; 9],
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Socks4Reply {
        Granted,
        InvalidReply,
        Rejected,
        HostUnreachable,
        UserIdMismatch,
        UnknownStatus,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Socks5Status {
        Ok,
        InvalidLength,
        UnexpectedVersion,
        UnexpectedAuth,
        ServerError,
        UnknownAddressType,
    }

    struct Socks5Response {
        status: Socks5Status,
        // The wire byte to report for errors that carry a NetLog parameter.
        value: u8,
        // Full reply size after a successful CONNECT response prefix.
        reply_size: i32,
    }

    extern "Rust" {
        fn socks4_connect_request(ipv4: &[u8], port: u16) -> Socks4Request;
        fn socks4_reply_size() -> i32;
        fn parse_socks4_reply(input: &[u8]) -> Socks4Reply;

        fn socks5_greeting() -> &'static [u8];
        fn socks5_greeting_reply_size() -> i32;
        fn parse_socks5_greeting(input: &[u8]) -> Socks5Response;

        // Zero means the hostname length cannot be encoded.
        fn socks5_connect_request_size(host_len: usize) -> usize;
        fn write_socks5_connect_request(host: &[u8], port: u16, output: &mut [u8]) -> bool;

        // Includes the domain length byte or the first byte of a numeric
        // address. The native reader requests this much before parsing.
        fn socks5_reply_prefix_size() -> i32;
        fn parse_socks5_reply_prefix(input: &[u8]) -> Socks5Response;
    }
}

use ffi::{Socks4Reply, Socks4Request, Socks5Response, Socks5Status};

const SOCKS4_REPLY_SIZE: usize = 8;
const SOCKS5_VERSION: u8 = 5;
const CONNECT: u8 = 1;
const NO_AUTH: u8 = 0;
const IPV4: u8 = 1;
const DOMAIN: u8 = 3;
const IPV6: u8 = 4;
static SOCKS5_GREETING: [u8; 3] = [SOCKS5_VERSION, 1, NO_AUTH];
const SOCKS5_GREETING_REPLY_SIZE: i32 = 2;
const SOCKS5_REPLY_PREFIX_SIZE: i32 = 5;
const SOCKS5_CONNECT_PREFIX: [u8; 4] = [SOCKS5_VERSION, CONNECT, 0, DOMAIN];
const SOCKS5_CONNECT_OVERHEAD: usize = SOCKS5_CONNECT_PREFIX.len() + 1 + 2;

fn socks4_connect_request(ipv4: &[u8], port: u16) -> Socks4Request {
    // The native caller resolves only IPv4 addresses for SOCKS4.
    let [a, b, c, d] = *ipv4 else {
        panic!("SOCKS4 requires an IPv4 address");
    };
    let [port_high, port_low] = port.to_be_bytes();
    // The final zero terminates the empty user ID.
    Socks4Request { bytes: [4, CONNECT, port_high, port_low, a, b, c, d, 0] }
}

fn socks4_reply_size() -> i32 {
    SOCKS4_REPLY_SIZE as i32
}

fn parse_socks4_reply(input: &[u8]) -> Socks4Reply {
    if input.len() != SOCKS4_REPLY_SIZE || input[0] != 0 {
        return Socks4Reply::InvalidReply;
    }

    // The final six bytes do not affect the CONNECT result.
    match input[1] {
        0x5a => Socks4Reply::Granted,
        0x5b => Socks4Reply::Rejected,
        0x5c => Socks4Reply::HostUnreachable,
        0x5d => Socks4Reply::UserIdMismatch,
        _ => Socks4Reply::UnknownStatus,
    }
}

fn socks5_greeting() -> &'static [u8] {
    &SOCKS5_GREETING
}

fn socks5_greeting_reply_size() -> i32 {
    SOCKS5_GREETING_REPLY_SIZE
}

fn parse_socks5_greeting(input: &[u8]) -> Socks5Response {
    match *input {
        [version, _] if version != SOCKS5_VERSION => {
            socks5_error(Socks5Status::UnexpectedVersion, version)
        }
        [_, NO_AUTH] => Socks5Response { status: Socks5Status::Ok, value: 0, reply_size: 0 },
        [_, method] => socks5_error(Socks5Status::UnexpectedAuth, method),
        _ => socks5_error(Socks5Status::InvalidLength, 0),
    }
}

fn socks5_connect_request_size(host_len: usize) -> usize {
    if host_len > usize::from(u8::MAX) {
        return 0;
    }
    SOCKS5_CONNECT_OVERHEAD + host_len
}

fn write_socks5_connect_request(host: &[u8], port: u16, output: &mut [u8]) -> bool {
    let len = socks5_connect_request_size(host.len());
    if len == 0 || output.len() != len {
        return false;
    }

    let (prefix, rest) = output.split_at_mut(SOCKS5_CONNECT_PREFIX.len());
    prefix.copy_from_slice(&SOCKS5_CONNECT_PREFIX);
    rest[0] = host.len() as u8;
    let (hostname, port_bytes) = rest[1..].split_at_mut(host.len());
    hostname.copy_from_slice(host);
    port_bytes.copy_from_slice(&port.to_be_bytes());
    true
}

fn socks5_reply_prefix_size() -> i32 {
    SOCKS5_REPLY_PREFIX_SIZE
}

fn parse_socks5_reply_prefix(input: &[u8]) -> Socks5Response {
    let [version, status, reserved, address_type, address_first] = *input else {
        return socks5_error(Socks5Status::InvalidLength, 0);
    };
    if version != SOCKS5_VERSION || reserved != 0 {
        // Chromium reports the version byte even for a nonzero reserved byte.
        return socks5_error(Socks5Status::UnexpectedVersion, version);
    }
    if status != 0 {
        return socks5_error(Socks5Status::ServerError, status);
    }

    let remaining_address_bytes = match address_type {
        IPV4 => 4 - 1,
        DOMAIN => i32::from(address_first),
        IPV6 => 16 - 1,
        _ => return socks5_error(Socks5Status::UnknownAddressType, address_type),
    };
    Socks5Response {
        status: Socks5Status::Ok,
        value: 0,
        reply_size: SOCKS5_REPLY_PREFIX_SIZE + remaining_address_bytes + 2,
    }
}

fn socks5_error(status: Socks5Status, value: u8) -> Socks5Response {
    Socks5Response { status, value, reply_size: 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socks4_request_uses_destination_port_and_empty_user_id() {
        let request = socks4_connect_request(&[192, 0, 2, 255], 0xabcd);
        assert_eq!(request.bytes, [4, 1, 0xab, 0xcd, 192, 0, 2, 255, 0]);
    }

    #[test]
    fn socks5_connect_request_preserves_host_octets_and_port() {
        assert_eq!(socks5_greeting(), &[5, 1, 0]);
        for host in [&[][..], &[0, 0x80, 0xff], &[0x9a; 255]] {
            let mut request = vec![0; socks5_connect_request_size(host.len())];
            assert!(write_socks5_connect_request(host, 0xabcd, &mut request));
            assert_eq!(request[..5], [5, 1, 0, 3, host.len() as u8]);
            assert_eq!(&request[5..request.len() - 2], host);
            assert_eq!(request[request.len() - 2..], [0xab, 0xcd]);
        }

        assert_eq!(socks5_connect_request_size(256), 0);
        let mut output = [0xaa; 7];
        assert!(!write_socks5_connect_request(&[0; 256], 80, &mut output));
        assert!(!write_socks5_connect_request(b"x", 80, &mut output));
        assert_eq!(output, [0xaa; 7]);
    }

    #[test]
    fn socks5_reply_sizes_include_address_and_port() {
        for (address_type, address_first, expected_size) in
            [(1, 127, 10), (4, 255, 22), (3, 0, 7), (3, 255, 262)]
        {
            let response = parse_socks5_reply_prefix(&[5, 0, 0, address_type, address_first]);
            assert_eq!(response.status, Socks5Status::Ok);
            assert_eq!(response.reply_size, expected_size);
        }
    }

    #[test]
    fn truncated_replies_do_not_parse() {
        assert_eq!(parse_socks4_reply(&[0, 0x5a]), Socks4Reply::InvalidReply);
        assert_eq!(parse_socks5_greeting(&[5]).status, Socks5Status::InvalidLength);
        assert_eq!(
            parse_socks5_reply_prefix(&[5, 0, 0, 3]).status,
            Socks5Status::InvalidLength
        );
    }
}
