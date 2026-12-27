// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use crate::errors::{ERR_MSG_TOO_BIG, ERR_NO_BUFFER_SPACE, ERR_SOCKET_NOT_CONNECTED};
use std::collections::VecDeque;

const RECEIVE_CAP: usize = 64;
const SEND_CAP: usize = 1024;

#[cxx::bridge(namespace = "net::delayed_datagram")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum ReadAction {
        Wait,
        Timer,
        Packet,
        Error,
    }

    struct ReadPlan {
        action: ReadAction,
        delay_us: i64,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum WriteAction {
        PassThrough,
        Reject,
        Drop,
        Queue,
    }

    struct WritePlan {
        action: WriteAction,
        error: i32,
    }

    struct Tos {
        dscp: i32,
        ecn: i32,
    }

    struct Send {
        id: usize,
        bytes: Vec<u8>,
        apply_tos: bool,
        tos: Tos,
        confirm: bool,
    }

    struct SendTimer {
        should_start: bool,
        delay_us: i64,
    }

    extern "Rust" {
        type State;

        fn new_state(
            half_rtt_us: i64,
            shape_upload: bool,
            throttle_upload: bool,
            throttle_download: bool,
        ) -> Box<State>;
        fn connected(self: &State) -> bool;
        fn connect_result(self: &mut State, result: i32);
        fn close(self: &mut State);
        fn shapes_upload(self: &State) -> bool;
        fn begin_read_ahead(self: &mut State) -> bool;
        fn read_failed(self: &mut State, error: i32) -> bool;
        fn receive(self: &mut State, bytes: &[u8], tos: Tos, now_us: i64) -> bool;
        fn grant_download(self: &mut State, now_us: i64);
        fn read_plan(self: &State, now_us: i64) -> ReadPlan;
        fn copy_packet(self: &mut State, destination: &mut [u8]) -> i32;
        fn take_read_error(self: &mut State) -> i32;
        fn last_tos(self: &State) -> Tos;
        fn configure_tos(self: &mut State, dscp: i32, ecn: i32, set_dscp: bool, set_ecn: bool);
        fn configure_confirm(self: &mut State, confirm: bool);
        fn write_plan(self: &State) -> WritePlan;
        fn enqueue_send(self: &mut State, bytes: &[u8], now_us: i64) -> usize;
        fn grant_upload(self: &mut State, id: usize, now_us: i64);
        fn plan_send_timer(self: &State, now_us: i64) -> SendTimer;
        fn take_send(self: &mut State) -> Send;
        fn finish_send(self: &mut State, result: i32) -> bool;
    }
}

use ffi::{ReadAction, ReadPlan, Send, SendTimer, Tos, WriteAction, WritePlan};

struct Received {
    bytes: Vec<u8>,
    tos: Tos,
}

struct PendingSend {
    packet: Send,
    send_at: Option<i64>,
}

pub struct State {
    half_rtt_us: i64,
    shape_upload: bool,
    throttle_upload: bool,
    throttle_download: bool,
    connected: bool,
    reading: bool,
    persistent_read_error: Option<i32>,
    recoverable_read_error: Option<i32>,
    throttled_read: Option<Received>,
    received: VecDeque<(i64, Received)>,
    last_tos: Tos,
    send_tos: Option<Tos>,
    send_confirm: bool,
    sends: VecDeque<PendingSend>,
    // Throttle grants are ordered even if the front write is still in flight.
    granted: usize,
    next_id: usize,
    sending: bool,
    write_error: Option<i32>,
}

fn default_tos() -> Tos {
    Tos { dscp: 0, ecn: 0 }
}

fn new_state(
    half_rtt_us: i64,
    shape_upload: bool,
    throttle_upload: bool,
    throttle_download: bool,
) -> Box<State> {
    Box::new(State {
        half_rtt_us,
        shape_upload,
        throttle_upload,
        throttle_download,
        connected: false,
        reading: false,
        persistent_read_error: None,
        recoverable_read_error: None,
        throttled_read: None,
        received: VecDeque::new(),
        last_tos: default_tos(),
        send_tos: None,
        send_confirm: false,
        sends: VecDeque::new(),
        granted: 0,
        next_id: 1,
        sending: false,
        write_error: None,
    })
}

impl State {
    fn connected(&self) -> bool {
        self.connected
    }

    fn connect_result(&mut self, result: i32) {
        if result == 0 {
            self.connected = true;
        }
    }

    fn close(&mut self) {
        self.connected = false;
        self.reading = false;
        self.persistent_read_error = None;
        self.recoverable_read_error = None;
        self.throttled_read = None;
        self.received.clear();
        self.last_tos = default_tos();
        self.send_tos = None;
        self.send_confirm = false;
        self.sends.clear();
        self.granted = 0;
        self.sending = false;
        self.write_error = None;
    }

    fn shapes_upload(&self) -> bool {
        self.shape_upload
    }

    fn begin_read_ahead(&mut self) -> bool {
        if self.reading
            || self.persistent_read_error.is_some()
            || self.recoverable_read_error.is_some()
            || self.throttled_read.is_some()
            || self.received.len() >= RECEIVE_CAP
        {
            return false;
        }
        self.reading = true;
        true
    }

    fn read_failed(&mut self, error: i32) -> bool {
        self.reading = false;
        if error == ERR_MSG_TOO_BIG {
            self.recoverable_read_error = Some(error);
        } else {
            self.persistent_read_error = Some(error);
        }
        self.received.is_empty()
    }

    fn receive(&mut self, bytes: &[u8], tos: Tos, now_us: i64) -> bool {
        self.reading = false;
        let packet = Received { bytes: bytes.to_vec(), tos };
        if self.throttle_download && !bytes.is_empty() {
            self.throttled_read = Some(packet);
            return true;
        }
        self.received.push_back((now_us.saturating_add(self.half_rtt_us), packet));
        false
    }

    fn grant_download(&mut self, now_us: i64) {
        let packet = self.throttled_read.take().expect("download grant without packet");
        self.received.push_back((now_us.saturating_add(self.half_rtt_us), packet));
    }

    fn read_plan(&self, now_us: i64) -> ReadPlan {
        if let Some((deadline, _)) = self.received.front() {
            if now_us < *deadline {
                return ReadPlan {
                    action: ReadAction::Timer,
                    delay_us: deadline.saturating_sub(now_us),
                };
            }
            return ReadPlan { action: ReadAction::Packet, delay_us: 0 };
        }
        let action =
            if self.persistent_read_error.is_some() || self.recoverable_read_error.is_some() {
                ReadAction::Error
            } else {
                ReadAction::Wait
            };
        ReadPlan { action, delay_us: 0 }
    }

    fn copy_packet(&mut self, destination: &mut [u8]) -> i32 {
        let packet = self.take_packet();
        if packet.len() > destination.len() {
            return ERR_MSG_TOO_BIG;
        }
        destination[..packet.len()].copy_from_slice(&packet);
        i32::try_from(packet.len()).expect("datagram length")
    }

    fn take_packet(&mut self) -> Vec<u8> {
        // Even a truncated datagram is consumed and updates the observed TOS.
        let (_, packet) = self.received.pop_front().expect("packet delivery without packet");
        self.last_tos = packet.tos;
        packet.bytes
    }

    fn take_read_error(&mut self) -> i32 {
        self.persistent_read_error
            .or_else(|| self.recoverable_read_error.take())
            .expect("error delivery without error")
    }

    fn last_tos(&self) -> Tos {
        Tos { dscp: self.last_tos.dscp, ecn: self.last_tos.ecn }
    }

    fn configure_tos(&mut self, dscp: i32, ecn: i32, set_dscp: bool, set_ecn: bool) {
        let tos = self.send_tos.get_or_insert_with(default_tos);
        if set_dscp {
            tos.dscp = dscp;
        }
        if set_ecn {
            tos.ecn = ecn;
        }
    }

    fn configure_confirm(&mut self, confirm: bool) {
        self.send_confirm = confirm;
    }

    fn write_plan(&self) -> WritePlan {
        if !self.connected {
            return WritePlan {
                action: WriteAction::Reject,
                error: self.write_error.unwrap_or(ERR_SOCKET_NOT_CONNECTED),
            };
        }
        let action = if !self.shape_upload {
            WriteAction::PassThrough
        } else if self.sends.len() == SEND_CAP {
            WriteAction::Drop
        } else {
            WriteAction::Queue
        };
        WritePlan { action, error: 0 }
    }

    fn enqueue_send(&mut self, bytes: &[u8], now_us: i64) -> usize {
        let id = self.next_id;
        self.next_id = id.checked_add(1).expect("exhausted datagram identifiers");
        let tos = self
            .send_tos
            .as_ref()
            .map_or_else(default_tos, |tos| Tos { dscp: tos.dscp, ecn: tos.ecn });
        let send_at = if self.throttle_upload {
            None
        } else {
            self.granted += 1;
            Some(now_us.saturating_add(self.half_rtt_us))
        };
        self.sends.push_back(PendingSend {
            packet: Send {
                id,
                bytes: bytes.to_vec(),
                apply_tos: self.send_tos.is_some(),
                tos,
                confirm: self.send_confirm,
            },
            send_at,
        });
        id
    }

    fn grant_upload(&mut self, id: usize, now_us: i64) {
        let pending = &mut self.sends[self.granted];
        assert_eq!(pending.packet.id, id);
        pending.send_at = Some(now_us.saturating_add(self.half_rtt_us));
        self.granted += 1;
    }

    fn plan_send_timer(&self, now_us: i64) -> SendTimer {
        if !self.sending {
            if let Some(deadline) = self.sends.front().and_then(|pending| pending.send_at) {
                return SendTimer {
                    should_start: true,
                    delay_us: deadline.saturating_sub(now_us).max(0),
                };
            }
        }
        SendTimer { should_start: false, delay_us: 0 }
    }

    fn take_send(&mut self) -> Send {
        assert!(!self.sending);
        assert!(self.granted > 0);
        self.granted -= 1;
        self.sending = true;
        self.sends.pop_front().expect("queued send disappeared").packet
    }

    fn finish_send(&mut self, result: i32) -> bool {
        self.sending = false;
        let fatal = result < 0 && result != ERR_MSG_TOO_BIG && result != ERR_NO_BUFFER_SPACE;
        if fatal {
            self.connected = false;
            self.write_error = Some(result);
            self.sends.clear();
            self.granted = 0;
        }
        fatal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_delivery_including_empty_packets_then_recoverable_error() {
        let mut s = new_state(12, true, false, false);
        assert!(s.begin_read_ahead());
        assert!(!s.receive(&[], Tos { dscp: 2, ecn: 1 }, 0));
        assert!(s.begin_read_ahead());
        assert!(!s.receive(b"abc", default_tos(), 2));
        assert!(!s.read_failed(ERR_MSG_TOO_BIG));
        assert_eq!(s.read_plan(10).delay_us, 2);
        assert_eq!(s.read_plan(12).action, ReadAction::Packet);
        assert!(s.take_packet().is_empty());
        assert_eq!(s.last_tos().dscp, 2);
        assert_eq!(s.read_plan(13).action, ReadAction::Timer);
        assert_eq!(s.take_packet(), b"abc");
        assert_eq!(s.read_plan(14).action, ReadAction::Error);
        assert_eq!(s.take_read_error(), ERR_MSG_TOO_BIG);
        assert!(s.begin_read_ahead());
        assert!(s.read_failed(ERR_SOCKET_NOT_CONNECTED));
        assert_eq!(s.take_read_error(), ERR_SOCKET_NOT_CONNECTED);
        assert_eq!(s.take_read_error(), ERR_SOCKET_NOT_CONNECTED);
    }

    #[test]
    fn grant_precedes_latency_and_each_send_snapshots_its_metadata() {
        let mut s = new_state(12, true, true, true);
        assert!(s.receive(b"data", default_tos(), 1));
        assert!(!s.begin_read_ahead());
        s.grant_download(13);
        assert_eq!(s.read_plan(13).delay_us, 12);
        s.connect_result(0);
        s.configure_tos(3, 1, true, true);
        s.configure_confirm(true);
        let a = s.enqueue_send(b"one", 0);
        s.configure_tos(0, 2, false, true);
        s.configure_confirm(false);
        let b = s.enqueue_send(b"two", 0);
        assert!(!s.plan_send_timer(5).should_start);
        s.grant_upload(a, 20);
        assert_eq!(s.plan_send_timer(25).delay_us, 7);
        let first = s.take_send();
        assert!(first.confirm);
        assert_eq!((first.tos.dscp, first.tos.ecn), (3, 1));
        s.grant_upload(b, 23);
        assert!(!s.plan_send_timer(50).should_start);
        assert!(!s.finish_send(ERR_NO_BUFFER_SPACE));
        let next = s.take_send();
        assert_eq!((next.tos.dscp, next.tos.ecn), (3, 2));
        assert!(!next.confirm);
        assert!(s.finish_send(crate::errors::ERR_CONNECTION_RESET));
        assert_eq!(s.write_plan().error, crate::errors::ERR_CONNECTION_RESET);
        s.close();
        assert_eq!(s.write_plan().error, ERR_SOCKET_NOT_CONNECTED);
    }

    #[test]
    fn capacity_blocks_read_ahead_and_drops_new_sends() {
        let mut s = new_state(1, true, false, false);
        s.connect_result(0);
        for _ in 0..RECEIVE_CAP {
            assert!(s.begin_read_ahead());
            assert!(!s.receive(&[1], default_tos(), 1));
        }
        assert!(!s.begin_read_ahead());
        for _ in 0..SEND_CAP {
            assert_eq!(s.write_plan().action, WriteAction::Queue);
            s.enqueue_send(&[1], 0);
        }
        assert_eq!(s.write_plan().action, WriteAction::Drop);
        s.close();
        assert!(!s.plan_send_timer(10).should_start);
    }
}
