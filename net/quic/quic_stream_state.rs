// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::{BTreeMap, HashMap, VecDeque};

#[cxx::bridge(namespace = "net::quic_stream_state")]
mod ffi {
    #[repr(u8)]
    enum Notice {
        Ignore,
        Start,
        Connected,
        Closed,
        ConnectFailed,
        Failed,
        Invalid,
    }
    struct Change {
        previous: u8,
        legal: bool,
        notice: Notice,
    }
    struct Stats {
        found: bool,
        sent: u64,
        acknowledged: u64,
    }
    struct Snapshot {
        id: u64,
        connection_error: i32,
        stream_error: i32,
        wire_error: u64,
        application_error: u64,
        sent_fin: bool,
        received_fin: bool,
        consumed: usize,
        done_reading: bool,
        first: bool,
        bytes_read: u64,
        bytes_written: u64,
    }

    extern "Rust" {
        type Handle;
        fn new_handle() -> Box<Handle>;
        fn save(self: &mut Handle, snapshot: Snapshot);
        fn snapshot(self: &Handle) -> Snapshot;
        fn error(self: &Handle) -> i32;
        fn set_error(self: &mut Handle, error: i32);

        type HeaderDelivery;
        fn new_header_delivery() -> Box<HeaderDelivery>;
        fn has_initial(self: &HeaderDelivery) -> bool;
        fn delivered(self: &HeaderDelivery) -> bool;
        fn accept_initial(self: &mut HeaderDelivery, frame: usize);
        fn deliver(self: &mut HeaderDelivery);
        fn initial_length(self: &HeaderDelivery) -> usize;
        fn set_trailing_length(self: &mut HeaderDelivery, frame: usize);
        fn trailing_length(self: &HeaderDelivery) -> usize;
        fn add_hints(self: &mut HeaderDelivery, frame: usize);
        fn has_hints(self: &HeaderDelivery) -> bool;
        fn take_hints(self: &mut HeaderDelivery) -> usize;

        type Bidi;
        fn new_bidi() -> Box<Bidi>;
        fn sent_headers(self: &Bidi) -> bool;
        fn header_write(self: &mut Bidi, result: i32);
        fn header_read(self: &mut Bidi, result: i32);
        fn set_send_automatically(self: &mut Bidi, send: bool);
        fn send_automatically(self: &Bidi) -> bool;
        fn closed(self: &mut Bidi, received: i64, sent: i64, first: bool);
        fn closed_received(self: &Bidi) -> i64;
        fn closed_sent(self: &Bidi) -> i64;
        fn closed_first(self: &Bidi) -> bool;

        type HttpStream;
        fn new_http_stream() -> Box<HttpStream>;
        fn http_phase(self: &HttpStream) -> u8;
        fn set_http_phase(self: &mut HttpStream, state: u8);
        fn take_http_phase(self: &mut HttpStream) -> u8;
        fn continue_http(self: &HttpStream, rv: i32) -> bool;
        fn headers_complete(self: &mut HttpStream, rv: i32, upload: bool) -> i32;
        fn read_upload_complete(self: &mut HttpStream, rv: i32) -> bool;
        fn should_write_upload(self: &mut HttpStream, bytes: i32, eof: bool) -> bool;
        fn upload_write_complete(self: &mut HttpStream, eof: bool);

        type Transport;
        fn new_transport() -> Box<Transport>;
        fn session_phase(self: &Transport) -> u8;
        fn connect_phase(self: &Transport) -> u8;
        fn set_connect_phase(self: &mut Transport, phase: u8);
        fn take_connect_phase(self: &mut Transport) -> u8;
        fn continue_connect(self: &Transport, rv: i32) -> bool;
        fn transition(self: &mut Transport, next: u8) -> Change;

        type SendStats;
        fn new_send_stats() -> Box<SendStats>;
        fn add_stream(self: &mut SendStats, id: u64, app_offset: u64) -> bool;
        fn sent(self: &mut SendStats, id: u64, offset: u64, length: u64);
        fn acknowledged(self: &mut SendStats, id: u64, offset: u64, length: u64);
        fn remove(self: &mut SendStats, id: u64);
        fn get_stats(self: &SendStats, id: u64) -> Stats;
    }
}

pub struct Handle {
    snapshot: ffi::Snapshot,
    error: i32,
}
fn new_handle() -> Box<Handle> {
    Box::new(Handle {
        snapshot: ffi::Snapshot {
            id: 0,
            connection_error: 0,
            stream_error: 0,
            wire_error: 0,
            application_error: 0,
            sent_fin: false,
            received_fin: false,
            consumed: 0,
            done_reading: false,
            first: false,
            bytes_read: 0,
            bytes_written: 0,
        },
        error: crate::errors::ERR_UNEXPECTED,
    })
}
impl Handle {
    fn save(&mut self, snapshot: ffi::Snapshot) {
        self.snapshot = snapshot;
    }
    fn snapshot(&self) -> ffi::Snapshot {
        ffi::Snapshot { ..self.snapshot }
    }
    fn error(&self) -> i32 {
        self.error
    }
    fn set_error(&mut self, error: i32) {
        self.error = error;
    }
}

pub struct HeaderDelivery {
    initial: Option<usize>,
    delivered: bool,
    trailers: usize,
    hints: VecDeque<usize>,
}
fn new_header_delivery() -> Box<HeaderDelivery> {
    Box::new(HeaderDelivery {
        initial: None,
        delivered: false,
        trailers: 0,
        hints: VecDeque::new(),
    })
}
impl HeaderDelivery {
    fn has_initial(&self) -> bool {
        self.initial.is_some()
    }
    fn delivered(&self) -> bool {
        self.delivered
    }
    fn accept_initial(&mut self, frame: usize) {
        self.initial = Some(frame);
    }
    fn deliver(&mut self) {
        self.delivered = true;
    }
    fn initial_length(&self) -> usize {
        self.initial.unwrap_or(0)
    }
    fn set_trailing_length(&mut self, frame: usize) {
        self.trailers = frame;
    }
    fn trailing_length(&self) -> usize {
        self.trailers
    }
    fn add_hints(&mut self, frame: usize) {
        self.hints.push_back(frame);
    }
    fn has_hints(&self) -> bool {
        !self.hints.is_empty()
    }
    fn take_hints(&mut self) -> usize {
        self.hints.pop_front().unwrap()
    }
}

pub struct Bidi {
    sent_headers: bool,
    sent: i64,
    received: i64,
    send_automatically: bool,
    closed_received: i64,
    closed_sent: i64,
    closed_first: bool,
}
fn new_bidi() -> Box<Bidi> {
    Box::new(Bidi {
        sent_headers: false,
        sent: 0,
        received: 0,
        send_automatically: true,
        closed_received: 0,
        closed_sent: 0,
        closed_first: false,
    })
}
impl Bidi {
    fn sent_headers(&self) -> bool {
        self.sent_headers
    }
    fn header_write(&mut self, result: i32) {
        if result >= 0 {
            self.sent = self.sent.wrapping_add(i64::from(result));
            self.sent_headers = true;
        }
    }
    fn header_read(&mut self, result: i32) {
        self.received = self.received.wrapping_add(i64::from(result));
    }
    fn set_send_automatically(&mut self, send: bool) {
        self.send_automatically = send;
    }
    fn send_automatically(&self) -> bool {
        self.send_automatically
    }
    fn closed(&mut self, received: i64, sent: i64, first: bool) {
        self.closed_received = received;
        self.closed_sent = sent;
        self.closed_first = first;
    }
    fn closed_received(&self) -> i64 {
        self.closed_received
    }
    fn closed_sent(&self) -> i64 {
        self.closed_sent
    }
    fn closed_first(&self) -> bool {
        self.closed_first
    }
}

const HTTP_NONE: u8 = 0;
const HTTP_READ_BODY: u8 = 6;
const HTTP_SEND_BODY: u8 = 8;
const HTTP_SEND_BODY_COMPLETE: u8 = 9;
const HTTP_OPEN: u8 = 10;

pub struct HttpStream(u8);
fn new_http_stream() -> Box<HttpStream> {
    Box::new(HttpStream(HTTP_NONE))
}
impl HttpStream {
    fn http_phase(&self) -> u8 {
        self.0
    }
    fn set_http_phase(&mut self, phase: u8) {
        self.0 = phase;
    }
    fn take_http_phase(&mut self) -> u8 {
        std::mem::replace(&mut self.0, HTTP_NONE)
    }
    fn continue_http(&self, rv: i32) -> bool {
        !matches!(self.0, HTTP_NONE | HTTP_OPEN) && rv != crate::errors::ERR_IO_PENDING
    }
    fn headers_complete(&mut self, rv: i32, upload: bool) -> i32 {
        if rv < 0 {
            return rv;
        }
        self.0 = if upload { HTTP_READ_BODY } else { HTTP_OPEN };
        0
    }
    fn read_upload_complete(&mut self, rv: i32) -> bool {
        if rv < 0 {
            return false;
        }
        self.0 = HTTP_SEND_BODY;
        true
    }
    fn should_write_upload(&mut self, bytes: i32, eof: bool) -> bool {
        let write = bytes > 0 || eof;
        self.0 = if write { HTTP_SEND_BODY_COMPLETE } else { HTTP_OPEN };
        write
    }
    fn upload_write_complete(&mut self, eof: bool) {
        self.0 = if eof { HTTP_OPEN } else { HTTP_READ_BODY };
    }
}

const NEW: u8 = 0;
const CONNECTING: u8 = 1;
const CONNECTED: u8 = 2;
const CLOSED: u8 = 3;
const FAILED: u8 = 4;
pub struct Transport {
    session: u8,
    connect: u8,
}
fn new_transport() -> Box<Transport> {
    Box::new(Transport { session: NEW, connect: 0 })
}
impl Transport {
    fn session_phase(&self) -> u8 {
        self.session
    }
    fn connect_phase(&self) -> u8 {
        self.connect
    }
    fn set_connect_phase(&mut self, phase: u8) {
        self.connect = phase;
    }
    fn take_connect_phase(&mut self) -> u8 {
        std::mem::take(&mut self.connect)
    }
    fn continue_connect(&self, rv: i32) -> bool {
        rv == 0 && self.connect != 0
    }
    fn transition(&mut self, next: u8) -> ffi::Change {
        use ffi::Notice;
        let previous = self.session;
        if matches!(previous, CLOSED | FAILED) {
            return ffi::Change {
                previous,
                legal: matches!(next, CLOSED | FAILED),
                notice: Notice::Ignore,
            };
        }
        self.session = next;
        let (legal, notice) = match next {
            CONNECTING => (previous == NEW, Notice::Start),
            CONNECTED => (previous == CONNECTING, Notice::Connected),
            CLOSED => (previous == CONNECTED, Notice::Closed),
            FAILED if previous == CONNECTING => (true, Notice::ConnectFailed),
            FAILED => (previous == CONNECTED, Notice::Failed),
            _ => (false, Notice::Invalid),
        };
        ffi::Change { previous, legal, notice }
    }
}

struct Stream {
    offset: u64,
    sent_end: u64,
    prefix: u64,
    ranges: BTreeMap<u64, u64>,
}
pub struct SendStats(HashMap<u64, Stream>);
fn new_send_stats() -> Box<SendStats> {
    Box::new(SendStats(HashMap::new()))
}

impl SendStats {
    fn add_stream(&mut self, id: u64, app_offset: u64) -> bool {
        use std::collections::hash_map::Entry;
        if let Entry::Vacant(slot) = self.0.entry(id) {
            slot.insert(Stream {
                offset: app_offset,
                sent_end: 0,
                prefix: app_offset,
                ranges: BTreeMap::new(),
            });
            true
        } else {
            false
        }
    }
    fn sent(&mut self, id: u64, offset: u64, length: u64) {
        if length != 0 {
            if let Some(stream) = self.0.get_mut(&id) {
                stream.sent_end = stream.sent_end.max(offset.wrapping_add(length));
            }
        }
    }
    fn acknowledged(&mut self, id: u64, offset: u64, length: u64) {
        let Some(stream) = self.0.get_mut(&id) else { return };
        let mut end = offset.wrapping_add(length);
        let mut start = offset.max(stream.prefix);
        if length == 0 || end <= start {
            return;
        }

        // Join the preceding overlapping interval, then consume all following
        // intervals touched by the resulting range. Adjacent ranges coalesce.
        if let Some((&previous, &previous_end)) = stream.ranges.range(..=start).next_back() {
            if previous_end >= start {
                stream.ranges.remove(&previous);
                start = previous;
                end = end.max(previous_end);
            }
        }
        while let Some((&next, &next_end)) = stream.ranges.range(start..=end).next() {
            stream.ranges.remove(&next);
            end = end.max(next_end);
        }
        if start == stream.prefix {
            stream.prefix = end;
        } else {
            stream.ranges.insert(start, end);
        }
    }
    fn remove(&mut self, id: u64) {
        self.0.remove(&id);
    }
    fn get_stats(&self, id: u64) -> ffi::Stats {
        let Some(stream) = self.0.get(&id) else {
            return ffi::Stats { found: false, sent: 0, acknowledged: 0 };
        };
        let sent = stream.sent_end.saturating_sub(stream.offset);
        ffi::Stats { found: true, sent, acknowledged: sent.min(stream.prefix - stream.offset) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ack_range_bridge_and_duplicate_acknowledgements() {
        let mut stats = new_send_stats();
        assert!(stats.add_stream(4, 10));
        assert!(!stats.add_stream(4, 11));
        stats.sent(4, 10, 40);
        stats.acknowledged(4, 40, 10);
        stats.acknowledged(4, 20, 10);
        stats.acknowledged(4, 9, 25);
        assert_eq!(stats.get_stats(4).acknowledged, 24);
        stats.acknowledged(4, 33, 7);
        stats.acknowledged(4, 9, 7);
        assert_eq!(stats.get_stats(4).acknowledged, 40);
        stats.remove(4);
        assert!(!stats.get_stats(4).found);
    }
    #[test]
    fn terminal_transport_does_not_dispatch_twice() {
        let mut transport = new_transport();
        assert!(transport.transition(CONNECTING).legal);
        assert!(matches!(transport.transition(FAILED).notice, ffi::Notice::ConnectFailed));
        assert!(matches!(transport.transition(CLOSED).notice, ffi::Notice::Ignore));
        assert_eq!(transport.session_phase(), FAILED);
    }
}
