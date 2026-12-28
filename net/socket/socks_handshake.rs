// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::socks_handshake")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Operation {
        Resolve,
        Write,
        Read,
        Complete,
        Failed,
    }

    enum Socks5Phase {
        GreetingWrite,
        GreetingRead,
        ConnectWrite,
        ConnectRead,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Failure {
        Transport,
        Socks4Closed,
        InvalidReply,
        Rejected,
        HostUnreachable,
        UserIdMismatch,
        UnknownStatus,
        HostnameTooBig,
        GreetingClosed,
        ConnectClosed,
        UnexpectedVersion,
        UnexpectedAuth,
        ServerError,
        UnknownAddressType,
    }

    struct FailureInfo {
        reason: Failure,
        // The native error code or the wire byte for a parameterized NetLog error.
        value: i32,
    }

    extern "Rust" {
        type Handshake;

        fn new_socks4() -> Box<Handshake>;
        fn new_socks5(host: &[u8], port: u16) -> Box<Handshake>;
        fn operation(self: &Handshake) -> Operation;
        fn socks5_phase(self: &Handshake) -> Socks5Phase;
        fn write_bytes(self: &Handshake) -> &[u8];
        fn read_size(self: &Handshake) -> usize;
        fn failure(self: &Handshake) -> FailureInfo;

        fn resolved(self: &mut Handshake, result: i32, ipv4: &[u8], port: u16);
        // For a positive read, input contains only the newly received bytes.
        fn io_complete(self: &mut Handshake, result: i32, input: &[u8]);
    }
}

use ffi::{Failure, FailureInfo, Operation, Socks5Phase};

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
    value: u8,
    reply_size: usize,
}

const SOCKS4_REPLY_SIZE: usize = 8;
const SOCKS5_VERSION: u8 = 5;
const CONNECT: u8 = 1;
const NO_AUTH: u8 = 0;
const IPV4: u8 = 1;
const DOMAIN: u8 = 3;
const IPV6: u8 = 4;
static SOCKS5_GREETING: [u8; 3] = [SOCKS5_VERSION, 1, NO_AUTH];
const SOCKS5_GREETING_REPLY_SIZE: usize = 2;
const SOCKS5_REPLY_PREFIX_SIZE: usize = 5;
const SOCKS5_CONNECT_PREFIX: [u8; 4] = [SOCKS5_VERSION, CONNECT, 0, DOMAIN];
const SOCKS5_CONNECT_OVERHEAD: usize = SOCKS5_CONNECT_PREFIX.len() + 1 + 2;

fn socks4_connect_request(ipv4: &[u8], port: u16) -> [u8; 9] {
    // The native caller resolves only IPv4 addresses for SOCKS4.
    let [a, b, c, d] = *ipv4 else {
        panic!("SOCKS4 requires an IPv4 address");
    };
    let [port_high, port_low] = port.to_be_bytes();
    // The final zero terminates the empty user ID.
    [4, CONNECT, port_high, port_low, a, b, c, d, 0]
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
        DOMAIN => usize::from(address_first),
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

#[derive(Clone, Copy)]
enum WritePhase {
    Socks4,
    Greeting,
    Connect,
}

#[derive(Clone, Copy)]
enum ReadPhase {
    Socks4,
    Greeting,
    ConnectPrefix,
    ConnectTail(usize),
}

impl ReadPhase {
    fn size(self) -> usize {
        match self {
            Self::Socks4 => SOCKS4_REPLY_SIZE,
            Self::Greeting => SOCKS5_GREETING_REPLY_SIZE,
            Self::ConnectPrefix => SOCKS5_REPLY_PREFIX_SIZE,
            Self::ConnectTail(size) => size,
        }
    }
}

enum State {
    Resolve,
    Write(WritePhase, usize),
    Read(ReadPhase, usize),
    Complete,
    Failed(Failure, i32),
}

pub struct Handshake {
    state: State,
    request: Vec<u8>,
    reply_prefix: [u8; SOCKS4_REPLY_SIZE],
}

fn new_socks4() -> Box<Handshake> {
    Box::new(Handshake::new(State::Resolve, Vec::new()))
}

fn new_socks5(host: &[u8], port: u16) -> Box<Handshake> {
    let size = socks5_connect_request_size(host.len());
    if size == 0 {
        return Box::new(Handshake::new(State::Failed(Failure::HostnameTooBig, 0), Vec::new()));
    }
    let mut request = vec![0; size];
    assert!(write_socks5_connect_request(host, port, &mut request));
    Box::new(Handshake::new(State::Write(WritePhase::Greeting, 0), request))
}

impl Handshake {
    fn new(state: State, request: Vec<u8>) -> Self {
        Self { state, request, reply_prefix: [0; SOCKS4_REPLY_SIZE] }
    }

    fn operation(&self) -> Operation {
        match self.state {
            State::Resolve => Operation::Resolve,
            State::Write(..) => Operation::Write,
            State::Read(..) => Operation::Read,
            State::Complete => Operation::Complete,
            State::Failed(..) => Operation::Failed,
        }
    }

    fn socks5_phase(&self) -> Socks5Phase {
        match self.state {
            State::Write(WritePhase::Greeting, _) => Socks5Phase::GreetingWrite,
            State::Read(ReadPhase::Greeting, _) => Socks5Phase::GreetingRead,
            State::Write(WritePhase::Connect, _) => Socks5Phase::ConnectWrite,
            State::Read(ReadPhase::ConnectPrefix | ReadPhase::ConnectTail(_), _) => {
                Socks5Phase::ConnectRead
            }
            _ => unreachable!("SOCKS5 phase requested outside SOCKS5 I/O"),
        }
    }

    fn write_bytes(&self) -> &[u8] {
        let State::Write(phase, written) = self.state else {
            unreachable!("write bytes requested outside a write");
        };
        let bytes = match phase {
            WritePhase::Greeting => socks5_greeting(),
            WritePhase::Socks4 | WritePhase::Connect => self.request.as_slice(),
        };
        &bytes[written..]
    }

    fn read_size(&self) -> usize {
        let State::Read(phase, received) = self.state else {
            unreachable!("read size requested outside a read");
        };
        phase.size() - received
    }

    fn failure(&self) -> FailureInfo {
        let State::Failed(reason, value) = self.state else {
            unreachable!("failure requested before handshake failure");
        };
        FailureInfo { reason, value }
    }

    fn resolved(&mut self, result: i32, ipv4: &[u8], port: u16) {
        assert!(matches!(self.state, State::Resolve));
        if result != 0 {
            self.state = State::Failed(Failure::Transport, result);
            return;
        }
        self.request = socks4_connect_request(ipv4, port).to_vec();
        self.state = State::Write(WritePhase::Socks4, 0);
    }

    fn io_complete(&mut self, result: i32, input: &[u8]) {
        assert!(matches!(self.state, State::Write(..) | State::Read(..)));
        if result < 0 {
            self.state = State::Failed(Failure::Transport, result);
            return;
        }
        let result = result as usize;
        self.state = match self.state {
            State::Write(phase, written) => {
                // A zero-byte write leaves the same bytes pending.
                let remaining = self.write_bytes().len();
                assert!(result <= remaining);
                if result < remaining {
                    State::Write(phase, written + result)
                } else {
                    let phase = match phase {
                        WritePhase::Socks4 => ReadPhase::Socks4,
                        WritePhase::Greeting => ReadPhase::Greeting,
                        WritePhase::Connect => ReadPhase::ConnectPrefix,
                    };
                    State::Read(phase, 0)
                }
            }
            State::Read(phase, received) => {
                assert_eq!(result, input.len());
                self.consume_read(phase, received, input)
            }
            _ => unreachable!(),
        };
    }

    fn consume_read(&mut self, phase: ReadPhase, received: usize, input: &[u8]) -> State {
        if input.is_empty() {
            let reason = match phase {
                ReadPhase::Socks4 => Failure::Socks4Closed,
                ReadPhase::Greeting => Failure::GreetingClosed,
                ReadPhase::ConnectPrefix | ReadPhase::ConnectTail(_) => Failure::ConnectClosed,
            };
            return State::Failed(reason, 0);
        }

        let total = received + input.len();
        assert!(total <= phase.size());
        // The SOCKS5 bound address and port carry no information we use.
        if !matches!(phase, ReadPhase::ConnectTail(_)) {
            self.reply_prefix[received..total].copy_from_slice(input);
        }
        if total < phase.size() {
            return State::Read(phase, total);
        }

        match phase {
            ReadPhase::Socks4 => match parse_socks4_reply(&self.reply_prefix[..total]) {
                Socks4Reply::Granted => State::Complete,
                Socks4Reply::InvalidReply => State::Failed(Failure::InvalidReply, 0),
                Socks4Reply::Rejected => State::Failed(Failure::Rejected, 0),
                Socks4Reply::HostUnreachable => State::Failed(Failure::HostUnreachable, 0),
                Socks4Reply::UserIdMismatch => State::Failed(Failure::UserIdMismatch, 0),
                Socks4Reply::UnknownStatus => State::Failed(Failure::UnknownStatus, 0),
            },
            ReadPhase::Greeting => {
                let response = parse_socks5_greeting(&self.reply_prefix[..total]);
                socks5_next(response, |_| State::Write(WritePhase::Connect, 0))
            }
            ReadPhase::ConnectPrefix => {
                let response = parse_socks5_reply_prefix(&self.reply_prefix[..total]);
                socks5_next(response, |reply_size| {
                    let tail_size = reply_size - SOCKS5_REPLY_PREFIX_SIZE;
                    State::Read(ReadPhase::ConnectTail(tail_size), 0)
                })
            }
            ReadPhase::ConnectTail(_) => State::Complete,
        }
    }
}

fn socks5_next(response: Socks5Response, next: impl FnOnce(usize) -> State) -> State {
    let reason = match response.status {
        Socks5Status::Ok => return next(response.reply_size),
        Socks5Status::InvalidLength => Failure::InvalidReply,
        Socks5Status::UnexpectedVersion => Failure::UnexpectedVersion,
        Socks5Status::UnexpectedAuth => Failure::UnexpectedAuth,
        Socks5Status::ServerError => Failure::ServerError,
        Socks5Status::UnknownAddressType => Failure::UnknownAddressType,
    };
    State::Failed(reason, i32::from(response.value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socks4_request_uses_destination_port_and_empty_user_id() {
        let request = socks4_connect_request(&[192, 0, 2, 255], 0xabcd);
        assert_eq!(request, [4, 1, 0xab, 0xcd, 192, 0, 2, 255, 0]);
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
    fn socks5_handshake_drives_fragmented_io() {
        let mut flow = new_socks5(b"proxy.test", 80);
        assert_eq!(flow.write_bytes(), &[5, 1, 0]);
        flow.io_complete(1, &[]);
        flow.io_complete(0, &[]);
        assert_eq!(flow.write_bytes(), &[1, 0]);
        flow.io_complete(2, &[]);
        assert_eq!(flow.read_size(), 2);
        flow.io_complete(1, &[5]);
        assert_eq!(flow.read_size(), 1);
        flow.io_complete(1, &[0]);

        let request = b"\x05\x01\x00\x03\x0aproxy.test\x00\x50";
        assert_eq!(flow.write_bytes(), request);
        flow.io_complete(4, &[]);
        assert_eq!(flow.write_bytes(), &request[4..]);
        flow.io_complete((request.len() - 4) as i32, &[]);

        assert_eq!(flow.read_size(), 5);
        flow.io_complete(4, &[5, 0, 0, 3]);
        assert_eq!(flow.read_size(), 1);
        flow.io_complete(1, &[3]);
        assert_eq!(flow.read_size(), 5);
        flow.io_complete(1, b"x");
        assert_eq!(flow.read_size(), 4);
        flow.io_complete(4, b"yz\x00\x50");
        assert_eq!(flow.operation(), Operation::Complete);
    }

    #[test]
    fn truncated_replies_do_not_parse() {
        assert_eq!(parse_socks4_reply(&[0, 0x5a]), Socks4Reply::InvalidReply);
        assert_eq!(parse_socks5_greeting(&[5]).status, Socks5Status::InvalidLength);
        assert_eq!(parse_socks5_reply_prefix(&[5, 0, 0, 3]).status, Socks5Status::InvalidLength);
    }
}
