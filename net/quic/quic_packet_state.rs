// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::VecDeque;

#[cxx::bridge(namespace = "net::quic_packet_state")]
mod ffi {
    struct Datagram {
        offset: usize,
        length: usize,
        tos: u8,
    }
    struct Blob {
        bytes: Vec<u8>,
    }
    struct CacheEntry {
        error_field: u8,
        fields: Vec<Blob>,
        certs: Vec<Blob>,
    }
    struct QueuedRead {
        present: bool,
        result: i32,
    }
    struct PacketSample {
        log: bool,
        gap: i32,
        out_of_order: i32,
        ping_gap: i32,
        has_gap: bool,
        has_out_of_order: bool,
        has_ping_gap: bool,
    }
    struct ConnectionSamples {
        out_of_order: usize,
        out_of_order_large: usize,
        incorrect_id: i32,
        undecryptable: i32,
        duplicate: i32,
        blocked_received: i32,
        blocked_sent: i32,
        has_stream_frames: bool,
        frames_duplicated_per_thousand: i32,
        short_connection: bool,
        record_loss_rate: bool,
        loss_rate: f32,
    }
    #[repr(u8)]
    enum PacketCounter {
        IncorrectId,
        Undecryptable,
        Duplicate,
        BlockedReceived,
        BlockedSent,
    }
    #[repr(u8)]
    enum ReadAction {
        Packet,
        Ignore,
        Error,
    }
    #[repr(u8)]
    enum WriteAction {
        Written,
        Blocked,
        Error,
    }
    struct RetryPlan {
        delay_ms: i64,
        exhausted: bool,
        retries: i32,
    }

    extern "Rust" {
        fn parse_cache(input: &[u8]) -> CacheEntry;
        fn serialize_cache(
            server_config: &[u8],
            token: &[u8],
            sct: &[u8],
            hello_hash: &[u8],
            signature: &[u8],
            certs: &CxxVector<CxxString>,
        ) -> Vec<u8>;
        fn address_mismatch(
            first: &[u8],
            first_port: u16,
            second: &[u8],
            second_port: u16,
            address_base: i32,
            port_base: i32,
            match_base: i32,
        ) -> i32;

        type ConnectionMetrics;
        fn new_connection_metrics() -> Box<ConnectionMetrics>;
        fn ping_sent(self: &mut ConnectionMetrics);
        fn packet_received(self: &mut ConnectionMetrics, size: usize);
        fn packet_header(self: &mut ConnectionMetrics, number: u64) -> PacketSample;
        fn count(self: &mut ConnectionMetrics, counter: PacketCounter);
        fn frames(self: &mut ConnectionMetrics, total: i32, duplicate: i32);
        fn samples(self: &ConnectionMetrics) -> ConnectionSamples;
        fn loss_rate(self: &ConnectionMetrics) -> f32;

        type DatagramSocket;
        fn new_datagram_socket() -> Box<DatagramSocket>;
        fn phase(self: &DatagramSocket) -> u8;
        fn set_phase(self: &mut DatagramSocket, phase: u8);
        fn take_phase(self: &mut DatagramSocket) -> u8;
        fn continue_connect(self: &DatagramSocket, result: i32) -> bool;
        fn close(self: &mut DatagramSocket);
        fn request_sent(self: &DatagramSocket) -> bool;
        fn mark_sent(self: &mut DatagramSocket);
        fn defer_response(self: &mut DatagramSocket);
        fn resume_response(self: &mut DatagramSocket);
        fn send_result(self: &mut DatagramSocket, result: i32) -> i32;
        fn read_result(self: &mut DatagramSocket, result: i32) -> i32;
        fn header_result(self: &mut DatagramSocket, result: i32) -> i32;
        fn response_code(self: &mut DatagramSocket, status: i32) -> i32;
        fn queue_payload(self: &mut DatagramSocket, payload: &[u8], limit: usize) -> bool;
        fn read_payload(
            self: &mut DatagramSocket,
            destination: &mut [u8],
            limit: usize,
        ) -> QueuedRead;
        fn queued_payloads(self: &DatagramSocket) -> Vec<Blob>;

        type Reader;
        fn new_reader(packet_limit: i32, initial_deadline: i64) -> Box<Reader>;
        fn busy(self: &Reader) -> bool;
        fn start_read(self: &mut Reader);
        fn end_read(self: &mut Reader);
        fn reset_quantum(self: &mut Reader);
        fn needs_deadline(self: &Reader) -> bool;
        fn set_deadline(self: &mut Reader, deadline: i64);
        fn count_packet(self: &mut Reader) -> bool;
        fn time_expired(self: &mut Reader, now: i64) -> bool;
        fn add_datagram(self: &mut Reader, datagram: Datagram);
        fn has_datagram(self: &Reader) -> bool;
        fn pop_datagram(self: &mut Reader) -> Datagram;
        fn clear_datagrams(self: &mut Reader);
        fn single_read_result(result: i32) -> ReadAction;

        type Writer;
        fn new_writer(initial_ecn: u8) -> Box<Writer>;
        fn blocked(self: &Writer) -> bool;
        fn forced(self: &Writer) -> bool;
        fn force_block(self: &mut Writer, forced: bool) -> bool;
        fn set_in_progress(self: &mut Writer, active: bool);
        fn classify_write(self: &mut Writer, result: i32) -> WriteAction;
        fn record_ecn(self: &mut Writer, code: u8) -> bool;
        fn ecn_history(self: &Writer) -> u8;
        fn retries(self: &Writer) -> i32;
        fn schedule_retry(self: &mut Writer, result: i32, maximum: i32) -> RetryPlan;
        fn take_retries(self: &mut Writer) -> i32;
    }
}

pub struct Reader {
    pending: VecDeque<ffi::Datagram>,
    busy: bool,
    packets: i32,
    packet_limit: i32,
    deadline: i64,
}

fn new_reader(packet_limit: i32, initial_deadline: i64) -> Box<Reader> {
    Box::new(Reader {
        pending: VecDeque::new(),
        busy: false,
        packets: 0,
        packet_limit,
        deadline: initial_deadline,
    })
}

impl Reader {
    fn busy(&self) -> bool {
        self.busy
    }
    fn start_read(&mut self) {
        self.busy = true;
    }
    fn end_read(&mut self) {
        self.busy = false;
    }
    fn reset_quantum(&mut self) {
        self.packets = 0;
    }
    fn needs_deadline(&self) -> bool {
        self.packets == 0;
    }
    fn set_deadline(&mut self, deadline: i64) {
        self.deadline = deadline;
    }
    fn count_packet(&mut self) -> bool {
        if self.packets == i32::MAX {
            self.packets = 0;
            return true;
        }
        self.packets += 1;
        if self.packets > self.packet_limit {
            self.packets = 0;
            return true;
        }
        false
    }
    fn time_expired(&mut self, now: i64) -> bool {
        if now > self.deadline {
            self.packets = 0;
            return true;
        }
        false
    }
    fn add_datagram(&mut self, datagram: ffi::Datagram) {
        self.pending.push_back(datagram);
    }
    fn has_datagram(&self) -> bool {
        !self.pending.is_empty()
    }
    fn pop_datagram(&mut self) -> ffi::Datagram {
        self.pending.pop_front().unwrap()
    }
    fn clear_datagrams(&mut self) {
        self.pending.clear();
    }
}

fn single_read_result(result: i32) -> ffi::ReadAction {
    match result {
        0 | crate::errors::ERR_MSG_TOO_BIG => ffi::ReadAction::Ignore,
        n if n < 0 => ffi::ReadAction::Error,
        _ => ffi::ReadAction::Packet,
    }
}

pub struct Writer {
    forced: bool,
    in_progress: bool,
    retries: i32,
    ecn: u8,
    ecn_history: u8,
}
fn new_writer(initial_ecn: u8) -> Box<Writer> {
    Box::new(Writer {
        forced: false,
        in_progress: false,
        retries: 0,
        ecn: initial_ecn,
        ecn_history: 0,
    })
}
impl Writer {
    fn blocked(&self) -> bool {
        self.forced || self.in_progress
    }
    fn forced(&self) -> bool {
        self.forced
    }
    fn force_block(&mut self, forced: bool) -> bool {
        self.forced = forced;
        !self.blocked()
    }
    fn set_in_progress(&mut self, active: bool) {
        self.in_progress = active;
    }
    fn classify_write(&mut self, result: i32) -> ffi::WriteAction {
        if result == crate::errors::ERR_IO_PENDING {
            self.in_progress = true;
            ffi::WriteAction::Blocked
        } else if result < 0 {
            ffi::WriteAction::Error
        } else {
            ffi::WriteAction::Written
        }
    }
    fn record_ecn(&mut self, code: u8) -> bool {
        self.ecn_history |= 1 << (code & 7);
        let previous = std::mem::replace(&mut self.ecn, code);
        code != previous
    }
    fn ecn_history(&self) -> u8 {
        self.ecn_history
    }
    fn retries(&self) -> i32 {
        self.retries
    }
    fn schedule_retry(&mut self, result: i32, maximum: i32) -> ffi::RetryPlan {
        let eligible = result == crate::errors::ERR_NO_BUFFER_SPACE;
        let mut plan = ffi::RetryPlan {
            delay_ms: -1,
            exhausted: eligible && self.retries >= maximum,
            retries: self.retries,
        };
        if eligible && !plan.exhausted {
            plan.delay_ms = 1_i64 << self.retries;
            self.retries += 1;
            self.in_progress = true;
        }
        plan
    }
    fn take_retries(&mut self) -> i32 {
        std::mem::take(&mut self.retries)
    }
}

pub struct ConnectionMetrics {
    first: Option<u64>,
    latest: u64,
    largest: u64,
    packets: u64,
    previous_size: usize,
    size: usize,
    ping: bool,
    out_of_order: usize,
    out_of_order_large: usize,
    incorrect_id: i32,
    undecryptable: i32,
    duplicate: i32,
    blocked_received: i32,
    blocked_sent: i32,
    stream_frames: i32,
    frames_duplicated: i32,
}
fn new_connection_metrics() -> Box<ConnectionMetrics> {
    Box::new(ConnectionMetrics {
        first: None,
        latest: 0,
        largest: 0,
        packets: 0,
        previous_size: 0,
        size: 0,
        ping: false,
        out_of_order: 0,
        out_of_order_large: 0,
        incorrect_id: 0,
        undecryptable: 0,
        duplicate: 0,
        blocked_received: 0,
        blocked_sent: 0,
        stream_frames: 0,
        frames_duplicated: 0,
    })
}
impl ConnectionMetrics {
    fn ping_sent(&mut self) {
        self.ping = true;
    }
    fn packet_received(&mut self, size: usize) {
        self.previous_size = std::mem::replace(&mut self.size, size);
    }
    fn packet_header(&mut self, number: u64) -> ffi::PacketSample {
        let mut sample = ffi::PacketSample {
            log: true,
            gap: 0,
            out_of_order: 0,
            ping_gap: 0,
            has_gap: false,
            has_out_of_order: false,
            has_ping_gap: false,
        };
        if let Some(first) = self.first {
            if number < first {
                sample.log = false;
                return sample;
            }
            if number > self.largest {
                let delta = number - self.largest;
                if delta > 1 {
                    sample.has_gap = true;
                    sample.gap = (delta - 1) as i32;
                }
                self.largest = number;
            }
            if number < self.latest {
                self.out_of_order = self.out_of_order.wrapping_add(1);
                if self.previous_size < self.size {
                    self.out_of_order_large = self.out_of_order_large.wrapping_add(1);
                }
                sample.has_out_of_order = true;
                sample.out_of_order = (self.latest - number) as i32;
            } else if self.ping {
                sample.has_ping_gap = true;
                sample.ping_gap = (number - self.latest) as i32;
                self.ping = false;
            }
        } else {
            self.first = Some(number);
            self.largest = number;
            self.ping = false;
        }
        self.latest = number;
        self.packets = self.packets.wrapping_add(1);
        sample
    }
    fn count(&mut self, counter: ffi::PacketCounter) {
        use ffi::PacketCounter;
        let field = match counter {
            PacketCounter::IncorrectId => &mut self.incorrect_id,
            PacketCounter::Undecryptable => &mut self.undecryptable,
            PacketCounter::Duplicate => &mut self.duplicate,
            PacketCounter::BlockedReceived => &mut self.blocked_received,
            PacketCounter::BlockedSent => &mut self.blocked_sent,
            _ => return,
        };
        *field = field.wrapping_add(1);
    }
    fn frames(&mut self, total: i32, duplicate: i32) {
        self.stream_frames = self.stream_frames.wrapping_add(total);
        self.frames_duplicated = self.frames_duplicated.wrapping_add(duplicate);
    }
    fn loss_rate(&self) -> f32 {
        self.first.map_or(0.0, |first| {
            let span = (self.largest - first + 1) as f32;
            (span - self.packets as f32) / span
        })
    }
    fn samples(&self) -> ffi::ConnectionSamples {
        ffi::ConnectionSamples {
            out_of_order: self.out_of_order,
            out_of_order_large: self.out_of_order_large,
            incorrect_id: self.incorrect_id,
            undecryptable: self.undecryptable,
            duplicate: self.duplicate,
            blocked_received: self.blocked_received,
            blocked_sent: self.blocked_sent,
            has_stream_frames: self.stream_frames > 0,
            frames_duplicated_per_thousand: if self.stream_frames > 0 {
                self.frames_duplicated.wrapping_mul(1000) / self.stream_frames
            } else {
                0
            },
            short_connection: self.packets < 100,
            record_loss_rate: self.first.is_some_and(|first| self.largest - first >= 22),
            loss_rate: self.loss_rate(),
        }
    }
}

struct PickleReader<'a> {
    input: &'a [u8],
    offset: usize,
}

impl<'a> PickleReader<'a> {
    fn new(input: &'a [u8]) -> Option<Self> {
        let payload = u32::from_ne_bytes(input.get(..4)?.try_into().ok()?) as usize;
        let header = input.len().checked_sub(payload)?;
        if header < 4 || header % 4 != 0 {
            return None;
        }
        Some(Self { input: &input[header..], offset: 0 })
    }
    fn bytes(&mut self, length: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(length)?;
        let value = self.input.get(self.offset..end)?;
        self.offset = (end.saturating_add(3) & !3).min(self.input.len());
        Some(value)
    }
    fn integer(&mut self) -> Option<u32> {
        Some(u32::from_ne_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn blob(&mut self) -> Option<ffi::Blob> {
        let length = usize::try_from(self.integer()? as i32).ok()?;
        Some(ffi::Blob { bytes: self.bytes(length)?.to_vec() })
    }
}

fn parse_cache(input: &[u8]) -> ffi::CacheEntry {
    let parse = || -> Result<_, u8> {
        let mut reader = PickleReader::new(input).ok_or(1_u8)?;
        let version = reader.integer().ok_or(1_u8)?;
        if version != 2 {
            return Err(2);
        }
        let mut fields = Vec::with_capacity(5);
        for id in 3..=7 {
            fields.push(reader.blob().ok_or(id)?);
        }
        let count = reader.integer().ok_or(8_u8)?;
        let mut certs = Vec::new();
        // Allocate only for certificate bytes actually present in the input.
        for _ in 0..count {
            certs.push(reader.blob().ok_or(9_u8)?);
        }
        Ok((fields, certs))
    };
    match parse() {
        Ok((fields, certs)) => ffi::CacheEntry { error_field: 0, fields, certs },
        Err(error_field) => ffi::CacheEntry { error_field, fields: Vec::new(), certs: Vec::new() },
    }
}

fn serialize_cache(
    server_config: &[u8],
    token: &[u8],
    sct: &[u8],
    hello_hash: &[u8],
    signature: &[u8],
    certs: &cxx::CxxVector<cxx::CxxString>,
) -> Vec<u8> {
    let Ok(count) = u32::try_from(certs.len()) else { return Vec::new() };
    fn write_blob(out: &mut Vec<u8>, bytes: &[u8]) {
        let length = i32::try_from(bytes.len()).expect("pickle string exceeds int");
        out.extend_from_slice(&length.to_ne_bytes());
        out.extend_from_slice(bytes);
        out.resize((out.len() + 3) & !3, 0);
    }
    let mut out = vec![0; 4];
    out.extend_from_slice(&2_u32.to_ne_bytes());
    for bytes in [server_config, token, sct, hello_hash, signature] {
        write_blob(&mut out, bytes);
    }
    out.extend_from_slice(&count.to_ne_bytes());
    for cert in certs {
        write_blob(&mut out, cert.as_bytes());
    }
    let payload = u32::try_from(out.len() - 4).expect("pickle payload exceeds u32");
    out[..4].copy_from_slice(&payload.to_ne_bytes());
    out
}

fn address_mismatch(
    first: &[u8],
    first_port: u16,
    second: &[u8],
    second_port: u16,
    address_base: i32,
    port_base: i32,
    match_base: i32,
) -> i32 {
    fn normalized(ip: &[u8]) -> &[u8] {
        const MAPPED: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255];
        if ip.len() == 16 && ip.starts_with(MAPPED) {
            &ip[12..]
        } else {
            ip
        }
    }
    if first.is_empty() || second.is_empty() {
        return -1;
    }
    let first = normalized(first);
    let second = normalized(second);
    let same_family = (first.len() == 4) == (second.len() == 4);
    let base = if first != second {
        address_base
    } else if first_port != second_port {
        port_base
    } else {
        match_base
    };
    base + i32::from(!same_family) * 2 + i32::from(first.len() != 4)
}

const UDP_DISCONNECTED: u8 = 0;
const UDP_READ_REPLY: u8 = 5;
const UDP_PROCESS_HEADERS: u8 = 7;
const UDP_PROCESS_CODE: u8 = 9;
const UDP_OPEN: u8 = 10;

pub struct DatagramSocket {
    phase: u8,
    sent: bool,
    awaiting_response: bool,
    payloads: VecDeque<Vec<u8>>,
}
fn new_datagram_socket() -> Box<DatagramSocket> {
    Box::new(DatagramSocket {
        phase: UDP_DISCONNECTED,
        sent: false,
        awaiting_response: false,
        payloads: VecDeque::new(),
    })
}
impl DatagramSocket {
    fn phase(&self) -> u8 {
        self.phase
    }
    fn set_phase(&mut self, phase: u8) {
        self.phase = phase;
    }
    fn take_phase(&mut self) -> u8 {
        std::mem::replace(&mut self.phase, UDP_DISCONNECTED)
    }
    fn continue_connect(&self, result: i32) -> bool {
        !matches!(self.phase, UDP_DISCONNECTED | UDP_OPEN)
            && result != crate::errors::ERR_IO_PENDING
    }
    fn close(&mut self) {
        self.phase = UDP_DISCONNECTED;
        self.sent = false;
        self.awaiting_response = false;
    }
    fn request_sent(&self) -> bool {
        self.sent
    }
    fn mark_sent(&mut self) {
        self.sent = true;
    }
    fn defer_response(&mut self) {
        self.phase = UDP_OPEN;
        self.awaiting_response = true;
    }
    fn resume_response(&mut self) {
        if self.awaiting_response {
            self.phase = UDP_READ_REPLY;
            self.awaiting_response = false;
        }
    }
    fn send_result(&mut self, result: i32) -> i32 {
        if result >= 0 {
            self.phase = UDP_READ_REPLY;
            0
        } else {
            result
        }
    }
    fn read_result(&mut self, result: i32) -> i32 {
        if result >= 0 {
            self.phase = UDP_PROCESS_HEADERS;
            0
        } else {
            result
        }
    }
    fn header_result(&mut self, result: i32) -> i32 {
        if result == 0 {
            self.phase = UDP_PROCESS_CODE;
        }
        result
    }
    fn response_code(&mut self, status: i32) -> i32 {
        if status == 200 {
            self.phase = UDP_OPEN;
            0
        } else {
            crate::errors::ERR_TUNNEL_CONNECTION_FAILED
        }
    }
    fn queue_payload(&mut self, payload: &[u8], limit: usize) -> bool {
        if self.payloads.len() >= limit {
            return false;
        }
        self.payloads.push_back(payload.to_vec());
        true
    }
    fn read_payload(&mut self, destination: &mut [u8], limit: usize) -> ffi::QueuedRead {
        let Some(payload) = self.payloads.pop_front() else {
            return ffi::QueuedRead { present: false, result: 0 };
        };
        let result = if payload.len() > limit {
            crate::errors::ERR_MSG_TOO_BIG
        } else {
            destination[..payload.len()].copy_from_slice(&payload);
            i32::try_from(payload.len()).expect("datagram length exceeds int")
        };
        ffi::QueuedRead { present: true, result }
    }
    fn queued_payloads(&self) -> Vec<ffi::Blob> {
        self.payloads.iter().map(|bytes| ffi::Blob { bytes: bytes.clone() }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_yield_keeps_batch_and_refreshes_next_quantum() {
        let mut reader = new_reader(1, 100);
        reader.start_read();
        reader.add_datagram(ffi::Datagram { offset: 2, length: 3, tos: 1 });
        assert!(!reader.count_packet());
        assert!(!reader.time_expired(100));
        assert!(reader.count_packet());
        assert!(reader.busy() && reader.needs_deadline());
        assert_eq!(reader.pop_datagram().offset, 2);
    }
    #[test]
    fn retry_exhaustion_and_forced_block_are_independent() {
        let mut writer = new_writer(0);
        let exhausted = crate::errors::ERR_NO_BUFFER_SPACE;
        assert_eq!(writer.schedule_retry(exhausted, 2).delay_ms, 1);
        assert_eq!(writer.schedule_retry(exhausted, 2).delay_ms, 2);
        assert!(writer.schedule_retry(exhausted, 2).exhausted);
        assert!(!writer.force_block(true));
        writer.set_in_progress(false);
        assert!(writer.blocked());
        assert_eq!(writer.take_retries(), 2);
        assert!(writer.force_block(false));
    }
}
