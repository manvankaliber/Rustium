// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Duplex buffering for the socket BIO. Outstanding operations retain native
//! IOBuffers, so Rust owns the ring indices, readiness and errors without
//! borrowing a buffer while the transport or TLS provider has access to it.

use crate::errors::{ERR_CONNECTION_CLOSED, ERR_IO_PENDING};
use ffi::{Append, Read, ReadKind, Write};

#[cxx::bridge(namespace = "net::socket_bio")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum ReadKind {
        Start,
        Wait,
        Error,
        Copy,
    }
    struct Read {
        kind: ReadKind,
        offset: usize,
        result: i32,
        release: bool,
    }

    struct Append {
        offset: usize,
        first: usize,
        second: usize,
        result: i32,
    }

    struct Write {
        full: bool,
        empty: bool,
        offset: i32,
    }

    extern "Rust" {
        type Duplex;
        fn new_duplex(capacity: i32) -> Box<Duplex>;
        fn read_buffered(self: &Duplex) -> bool;
        fn read_pending(self: &Duplex) -> bool;
        fn next_read(self: &mut Duplex, length: usize) -> Read;
        fn read_result(self: &mut Duplex, result: i32, ready_only: bool);
        fn append(self: &mut Duplex, length: usize) -> Append;
        fn begin_write(self: &mut Duplex) -> i32;
        fn write_result(self: &mut Duplex, result: i32) -> Write;
        fn signal_read_error(self: &Duplex) -> bool;
    }
}

pub struct Duplex {
    read: i32,
    consumed: usize,
    capacity: usize,
    start: usize,
    used: usize,
    write: i32,
}

fn new_duplex(capacity: i32) -> Box<Duplex> {
    Box::new(Duplex {
        read: 0,
        consumed: 0,
        capacity: capacity.try_into().expect("negative BIO capacity"),
        start: 0,
        used: 0,
        write: 0,
    })
}

impl Duplex {
    fn read_buffered(&self) -> bool {
        self.read > 0
    }
    fn read_pending(&self) -> bool {
        self.read == ERR_IO_PENDING
    }

    fn write_failed(&self) -> bool {
        self.write != 0 && self.write != ERR_IO_PENDING
    }

    fn signal_read_error(&self) -> bool {
        self.read_pending() && self.write_failed()
    }

    fn next_read(&mut self, length: usize) -> Read {
        let mut plan = Read { kind: ReadKind::Error, offset: 0, result: self.read, release: false };
        if self.write_failed() && (self.read == 0 || self.read_pending()) {
            // A write failure wakes read waiters but must never hide buffered
            // data or replace an earlier read error.
            plan.result = self.write;
        } else if self.read == 0 {
            self.read = ERR_IO_PENDING;
            plan.kind = ReadKind::Start;
        } else if self.read_pending() {
            plan.kind = ReadKind::Wait;
        } else if self.read > 0 {
            let count = length.min(self.read as usize - self.consumed);
            plan.kind = ReadKind::Copy;
            plan.offset = self.consumed;
            plan.result = count as i32;
            self.consumed += count;
            if self.consumed == self.read as usize {
                self.read = 0;
                self.consumed = 0;
                plan.release = true;
            }
        }
        plan
    }

    fn read_result(&mut self, result: i32, ready_only: bool) {
        assert!(self.read_pending());
        assert_ne!(result, ERR_IO_PENDING);
        assert!(!ready_only || result <= 0);
        // OK from ReadIfReady's callback signals readiness. OK from Read is EOF.
        self.read = if result == 0 && !ready_only { ERR_CONNECTION_CLOSED } else { result };
    }

    fn append(&mut self, length: usize) -> Append {
        let mut plan = Append { offset: 0, first: 0, second: 0, result: 0 };
        if self.write_failed() {
            plan.result = self.write;
        } else if self.used == self.capacity {
            plan.result = ERR_IO_PENDING;
        } else {
            let count = (self.capacity - self.used).min(length);
            let tail = (self.start + self.used) % self.capacity;
            plan.offset = tail;
            plan.first = count.min(self.capacity - tail);
            plan.second = count - plan.first;
            plan.result = count as i32;
            self.used += count;
        }
        plan
    }

    fn begin_write(&mut self) -> i32 {
        if self.write != 0 || self.used == 0 {
            return 0;
        }
        self.write = ERR_IO_PENDING;
        (self.capacity - self.start).min(self.used) as i32
    }

    fn write_result(&mut self, result: i32) -> Write {
        assert_eq!(self.write, ERR_IO_PENDING);
        assert_ne!(result, ERR_IO_PENDING);
        let full = self.used == self.capacity;
        if result < 0 {
            self.write = result;
            self.used = 0;
        } else {
            let count = result as usize;
            assert!(count <= self.used && count <= self.capacity - self.start);
            self.start += count;
            self.used -= count;
            self.write = 0;
        }
        if self.start == self.capacity || self.used == 0 {
            self.start = 0;
        }
        Write { full, empty: self.used == 0, offset: self.start as i32 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::{ERR_FAILED, ERR_CONNECTION_RESET};

    #[test]
    fn read_if_ready_success_is_distinct_from_socket_eof() {
        let mut b = new_duplex(4);
        assert_eq!(b.next_read(8).kind, ReadKind::Start);
        assert_eq!(b.next_read(8).kind, ReadKind::Wait);
        b.read_result(0, true);
        assert_eq!(b.next_read(8).kind, ReadKind::Start);
        b.read_result(0, false);
        assert_eq!(b.next_read(8).result, ERR_CONNECTION_CLOSED);
    }

    #[test]
    fn buffered_data_and_read_errors_take_precedence_over_writes() {
        for read in [3, ERR_FAILED, ERR_IO_PENDING] {
            let mut b = new_duplex(4);
            b.next_read(8);
            if read != ERR_IO_PENDING {
                b.read_result(read, false);
            }
            assert_eq!(b.append(10).result, 4);
            assert_eq!(b.begin_write(), 4);
            assert!(b.write_result(ERR_CONNECTION_RESET).full);
            assert_eq!(b.signal_read_error(), read == ERR_IO_PENDING);
            if read == 3 {
                assert!(!b.next_read(2).release);
                let last = b.next_read(2);
                assert!(last.release);
                assert_eq!((last.offset, last.result), (2, 1));
            }
            assert_eq!(b.next_read(1).result, if read == ERR_FAILED { ERR_FAILED } else { ERR_CONNECTION_RESET });
        }
    }

    #[test]
    fn partial_writes_wrap_and_report_full_to_wakeup_exactly_once() {
        for size in 2..32 {
            for prefix in 1..size {
                let mut b = new_duplex(size);
                b.append((size - 1) as usize);
                assert_eq!(b.begin_write(), size - 1);
                assert!(!b.write_result(prefix).full);
                if prefix == size - 1 {
                    assert_eq!(b.append(size as usize).offset, 0);
                    continue;
                }
                assert_eq!(b.begin_write(), size - 1 - prefix);
                let more = b.append(size as usize);
                assert_eq!((more.first, more.second), (1, prefix as usize));
                assert_eq!(b.append(1).result, ERR_IO_PENDING);
                assert_eq!(b.begin_write(), 0);
                assert!(b.write_result(size - 1 - prefix).full);
                assert_eq!(b.begin_write(), 1);
                assert!(!b.write_result(1).full);
                assert_eq!(b.begin_write(), prefix);
                assert!(b.write_result(prefix).empty);
            }
        }
    }
}
