// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Stream readiness, TCP liveness, and datagram options shared by POSIX and Winsock.
use crate::errors::{
    ERR_ADDRESS_INVALID, ERR_INVALID_ARGUMENT, ERR_IO_PENDING, ERR_SOCKET_IS_CONNECTED,
    ERR_SOCKET_NOT_CONNECTED,
};
use ffi::{Action, DatagramOptions, Work};

#[cxx::bridge(namespace = "net::socket_io")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Action {
        StartRead,
        StartWrite,
        FailRead,
        FailWrite,
        Rearm,
        Done,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum Work {
        Ignore,
        Accept,
        Connect,
        Notify,
        Read,
        Write,
    }
    struct Operation {
        work: Work,
        length: i32,
    }
    struct Signals {
        failed: bool,
        readable: bool,
        writable: bool,
    }
    struct DatagramOptions {
        loopback: bool,
        ttl: u32,
        interface_index: u32,
    }
    extern "Rust" {
        fn connected_after_peek(idle: bool, result: i32, blocked: bool) -> bool;

        type Descriptor;
        fn new_descriptor() -> Box<Descriptor>;
        fn reset(self: &mut Descriptor);
        fn connecting(self: &Descriptor) -> bool;
        fn watch_connect(self: &mut Descriptor, status: i32) -> bool;
        fn watch_accept(self: &mut Descriptor);
        fn watch_read(self: &mut Descriptor, len: i32, ready_only: bool);
        fn watch_write(self: &mut Descriptor, len: i32);
        fn readable(self: &Descriptor) -> Operation;
        fn writable(self: &Descriptor) -> Operation;
        fn finish(self: &mut Descriptor, work: Work, result: i32) -> bool;
        type Datagram;
        fn new_datagram() -> Box<Datagram>;
        fn close(self: &mut Datagram);
        fn set_bound(self: &mut Datagram, bound: bool);
        fn bound(self: &Datagram) -> bool;
        fn set_interface(self: &mut Datagram, index: u32) -> i32;
        fn set_ttl(self: &mut Datagram, ttl: i32) -> i32;
        fn set_loopback(self: &mut Datagram, enabled: bool) -> i32;
        fn options(self: &Datagram) -> DatagramOptions;
        fn membership(
            self: &Datagram,
            family_len: usize,
            group_len: usize,
            source_len: usize,
            with_source: bool,
        ) -> i32;
        fn wait_read(self: &mut Datagram, len: i32);
        fn wait_write(self: &mut Datagram, len: i32);
        fn read_length(self: &Datagram) -> i32;
        fn write_length(self: &Datagram) -> i32;
        fn ready(failed: bool, read: bool, write: bool) -> Signals;
        fn next_action(self: &Datagram, signals: &mut Signals) -> Action;
    }
}

fn connected_after_peek(idle: bool, result: i32, blocked: bool) -> bool {
    if result < 0 {
        blocked
    } else {
        result > 0 && !idle
    }
}

#[derive(Default)]
pub struct Descriptor {
    accepting: bool,
    connecting: bool,
    // Zero denotes a readiness notification, which must not consume bytes.
    read: Option<i32>,
    write: Option<i32>,
}

fn new_descriptor() -> Box<Descriptor> {
    Box::default()
}

impl Descriptor {
    fn reset(&mut self) {
        *self = Self::default();
    }
    fn connecting(&self) -> bool {
        self.connecting
    }
    fn watch_connect(&mut self, status: i32) -> bool {
        // The socket may have received a reset between connect and registering
        // the descriptor with the message pump. Treat SO_ERROR == 0 as "wait".
        self.connecting = matches!(status,0 | ERR_IO_PENDING);
        self.connecting
    }
    fn watch_accept(&mut self) {
        self.accepting = true;
    }
    fn watch_read(&mut self, len: i32, ready_only: bool) {
        self.read = Some(if ready_only { 0 } else { len });
    }
    fn watch_write(&mut self, len: i32) {
        self.write = Some(len);
    }
    fn readable(&self) -> ffi::Operation {
        let work = match (self.accepting, self.read) {
            (true, _) => Work::Accept,
            (_, None) => Work::Ignore,
            (_, Some(0)) => Work::Notify,
            _ => Work::Read,
        };
        ffi::Operation { work, length: self.read.unwrap_or(0) }
    }
    fn writable(&self) -> ffi::Operation {
        let work = if self.connecting {
            Work::Connect
        } else if self.write.is_some() {
            Work::Write
        } else {
            Work::Ignore
        };
        ffi::Operation { work, length: self.write.unwrap_or(0) }
    }
    fn finish(&mut self, work: Work, result: i32) -> bool {
        if result == ERR_IO_PENDING {
            return false;
        }
        match work {
            Work::Accept => self.accepting = false,
            Work::Connect => self.connecting = false,
            Work::Read | Work::Notify => self.read = None,
            Work::Write => self.write = None,
            _ => return false,
        }
        true
    }
}

pub struct Datagram {
    bound: bool,
    loopback: bool,
    ttl: u32,
    interface_index: u32,
    read_len: i32,
    write_len: i32,
}

fn new_datagram() -> Box<Datagram> {
    Box::new(Datagram {
        bound: false,
        loopback: true,
        ttl: 1,
        interface_index: 0,
        read_len: 0,
        write_len: 0,
    })
}

fn ready(failed: bool, read: bool, write: bool) -> ffi::Signals {
    ffi::Signals { failed, readable: failed || read, writable: failed || write }
}

impl Datagram {
    fn close(&mut self) {
        self.bound = false;
        self.read_len = 0;
        self.write_len = 0;
    }
    fn bound(&self) -> bool {
        self.bound
    }
    fn set_bound(&mut self, bound: bool) {
        self.bound = bound;
    }
    fn set_interface(&mut self, index: u32) -> i32 {
        if self.bound {
            return ERR_SOCKET_IS_CONNECTED;
        }
        self.interface_index = index;
        0
    }
    fn set_ttl(&mut self, ttl: i32) -> i32 {
        if self.bound {
            return ERR_SOCKET_IS_CONNECTED;
        }
        if !(0..=255).contains(&ttl) {
            return ERR_INVALID_ARGUMENT;
        }
        self.ttl = ttl as u32;
        0
    }
    fn set_loopback(&mut self, enabled: bool) -> i32 {
        if self.bound {
            return ERR_SOCKET_IS_CONNECTED;
        }
        self.loopback = enabled;
        0
    }
    fn options(&self) -> DatagramOptions {
        DatagramOptions {
            loopback: self.loopback,
            ttl: self.ttl,
            interface_index: self.interface_index,
        }
    }
    fn membership(
        &self,
        family_len: usize,
        group_len: usize,
        source_len: usize,
        with_source: bool,
    ) -> i32 {
        if !self.bound {
            return ERR_SOCKET_NOT_CONNECTED;
        }
        if with_source && group_len != source_len {
            return ERR_INVALID_ARGUMENT;
        }
        if !matches!(group_len,4|16) || group_len != family_len {
            return ERR_ADDRESS_INVALID;
        }
        0
    }
    fn wait_read(&mut self, len: i32) {
        self.read_len = len;
    }
    fn wait_write(&mut self, len: i32) {
        self.write_len = len;
    }
    fn read_length(&self) -> i32 {
        self.read_len
    }
    fn write_length(&self) -> i32 {
        self.write_len
    }
    fn next_action(&self, signals: &mut ffi::Signals) -> Action {
        // Re-evaluate the pending write *after* the read callback. The
        // callback can also close the socket or start a new operation.
        if std::mem::take(&mut signals.readable) && self.read_len != 0 {
            return if signals.failed { Action::FailRead } else { Action::StartRead };
        }
        if std::mem::take(&mut signals.writable) && self.write_len != 0 {
            return if signals.failed { Action::FailWrite } else { Action::StartWrite };
        }
        if !signals.failed && (self.read_len != 0 || self.write_len != 0) {
            Action::Rearm
        } else {
            Action::Done
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_read_and_write() {
        let mut d = new_descriptor();
        d.watch_read(1024, false);
        d.watch_write(512);
        assert_eq!(d.readable().work,Work::Read);
        assert!(!d.finish(Work::Read,ERR_IO_PENDING));
        assert_eq!(d.readable().length,1024);
        assert!(d.finish(Work::Write,1));
        assert_eq!(d.writable().work,Work::Ignore);
        assert!(d.finish(Work::Read,0));
        d.watch_read(3, true);
        assert_eq!(d.readable().work,Work::Notify);
        assert_eq!(d.readable().length,0);
        d.reset();
        assert_eq!(d.readable().work,Work::Ignore);
    }
    #[test]
    fn registration_race_and_aborted_accept() {
        let mut d = new_descriptor();
        assert!(!d.watch_connect(-5));
        assert!(d.watch_connect(0));
        assert!(!d.finish(Work::Connect,ERR_IO_PENDING));
        assert_eq!(d.writable().work,Work::Connect);
        assert!(d.finish(Work::Connect,0));
        assert!(!d.connecting());
        d.watch_accept();
        assert!(!d.finish(Work::Accept,ERR_IO_PENDING));
        assert_eq!(d.readable().work,Work::Accept);
        assert!(d.finish(Work::Accept,-10));
    }
    #[test]
    fn peek_distinguishes_eof_data_and_idle() {
        for idle in [true, false] {
            assert!(connected_after_peek(idle,-1,true));
            assert!(!connected_after_peek(idle,-1,false));
            assert!(!connected_after_peek(idle,0,true));
            assert_eq!(connected_after_peek(idle,1,false),!idle);
        }
    }
    #[test]
    fn dispatch_once_per_signal() {
        let mut d = new_datagram();
        d.wait_read(8);
        let mut signals = ready(false, true, true);
        assert_eq!(d.next_action(&mut signals),Action::StartRead);
        d.wait_write(4);
        assert_eq!(d.next_action(&mut signals),Action::StartWrite);
        assert_eq!(d.next_action(&mut signals),Action::Rearm);
        let mut signals = ready(true, false, false);
        assert_eq!(d.next_action(&mut signals),Action::FailRead);
        d.close();
        assert_eq!(d.next_action(&mut signals),Action::Done);
    }
    #[test]
    fn multicast_precedence_and_reopen() {
        let mut d = new_datagram();
        assert!(d.options().loopback);
        assert_eq!(d.membership(4,16,4,true),ERR_SOCKET_NOT_CONNECTED);
        for ttl in [-1, 256] {
            assert_eq!(d.set_ttl(ttl),ERR_INVALID_ARGUMENT);
        }
        for ttl in [0, 255] {
            assert_eq!(d.set_ttl(ttl),0);
        }
        assert_eq!(d.set_interface(u32::MAX),0);
        d.set_bound(true);
        assert_eq!(d.set_ttl(-1),ERR_SOCKET_IS_CONNECTED);
        assert_eq!(d.set_loopback(false),ERR_SOCKET_IS_CONNECTED);
        assert_eq!(d.membership(4,16,4,true),ERR_INVALID_ARGUMENT);
        assert_eq!(d.membership(4,16,0,false),ERR_ADDRESS_INVALID);
        assert_eq!(d.membership(16,16,16,true),0);
        d.close();
        assert_eq!(d.options().ttl,255);
        assert_eq!(d.options().interface_index,u32::MAX);
    }
}
