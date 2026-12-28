// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::VecDeque;

#[cxx::bridge(namespace = "net::delayed_datagram_socket")]
mod ffi {
    struct Errors {
        disconnected: i32,
        message_too_big: i32,
        no_buffer_space: i32,
    }

    #[derive(Copy, Clone, Default)]
    struct Tos {
        dscp: i32,
        ecn: i32,
    }

    enum ReadAction {
        Wait,
        Timer,
        Copy,
        Error,
    }

    struct ReadPlan {
        action: ReadAction,
        delay_us: i64,
        error: i32,
    }

    enum WriteAction {
        Error,
        Passthrough,
        Drop,
        Queue,
    }

    struct WritePlan {
        action: WriteAction,
        error: i32,
    }

    enum ReceiveAction {
        Wait,
        Deliver,
        Throttle,
    }

    extern "Rust" {
        type Pipeline;
        fn new_pipeline(
            rtt_us: i64,
            throttle_download: bool,
            throttle_upload: bool,
            errors: Errors,
        ) -> Box<Pipeline>;
        fn reset(self: &mut Pipeline);
        fn connected(self: &Pipeline) -> bool;
        fn did_connect(self: &mut Pipeline, result: i32);
        fn start_read(self: &mut Pipeline) -> bool;
        fn finish_read(
            self: &mut Pipeline,
            now: i64,
            result: i32,
            data: &[u8],
            tos: Tos,
        ) -> ReceiveAction;
        fn grant_download(self: &mut Pipeline, now: i64);
        fn plan_read(self: &mut Pipeline, now: i64, consume_error: bool) -> ReadPlan;
        fn copy_packet(self: &mut Pipeline, dest: &mut [u8]) -> i32;
        fn last_tos(self: &Pipeline) -> Tos;
        fn write_passthrough(self: &Pipeline) -> bool;
        fn plan_write(self: &Pipeline) -> WritePlan;
        fn queue_send(self: &mut Pipeline, now: i64);
        fn grant_upload(self: &mut Pipeline, now: i64);
        fn next_send_delay(self: &Pipeline, now: i64) -> i64;
        fn start_send(self: &mut Pipeline) -> bool;
        fn finish_send(self: &mut Pipeline, result: i32) -> bool;
    }
}

use ffi::{Errors, ReadAction, ReadPlan, ReceiveAction, Tos, WriteAction, WritePlan};

const MAX_QUEUED_PACKETS: usize = 64;
const MAX_QUEUED_SEND_PACKETS: usize = 1024;

struct ReceivedPacket {
    data: Vec<u8>,
    tos: Tos,
    ready_at: i64,
}

pub struct Pipeline {
    latency_us: i64,
    throttle_download: bool,
    throttle_upload: bool,
    write_passthrough: bool,
    errors: Errors,
    connected: bool,
    write_error: i32,
    inner_read_pending: bool,
    terminal_read_error: Option<i32>,
    recoverable_read_error: Option<i32>,
    awaiting_download: Option<ReceivedPacket>,
    received: VecDeque<ReceivedPacket>,
    last_tos: Tos,
    // The corresponding native FIFO owns the IOBuffers and the platform-
    // specific send metadata. Rust owns admission and deadline order.
    send_deadlines: VecDeque<Option<i64>>,
    granted_sends: usize,
    inner_write_pending: bool,
}

fn new_pipeline(
    rtt_us: i64,
    throttle_download: bool,
    throttle_upload: bool,
    errors: Errors,
) -> Box<Pipeline> {
    Box::new(Pipeline {
        latency_us: rtt_us / 2,
        throttle_download,
        throttle_upload,
        write_passthrough: rtt_us <= 0 && !throttle_upload,
        errors,
        connected: false,
        write_error: 0,
        inner_read_pending: false,
        terminal_read_error: None,
        recoverable_read_error: None,
        awaiting_download: None,
        received: VecDeque::new(),
        last_tos: Tos::default(),
        send_deadlines: VecDeque::new(),
        granted_sends: 0,
        inner_write_pending: false,
    })
}

impl Pipeline {
    fn reset(&mut self) {
        self.connected = false;
        self.write_error = 0;
        self.inner_read_pending = false;
        self.terminal_read_error = None;
        self.recoverable_read_error = None;
        self.awaiting_download = None;
        self.received.clear();
        self.last_tos = Tos::default();
        self.send_deadlines.clear();
        self.granted_sends = 0;
        self.inner_write_pending = false;
    }

    fn connected(&self) -> bool {
        self.connected
    }

    fn did_connect(&mut self, result: i32) {
        if result == 0 {
            self.connected = true;
        }
    }

    fn start_read(&mut self) -> bool {
        if self.inner_read_pending
            || self.terminal_read_error.is_some()
            || self.recoverable_read_error.is_some()
            || self.awaiting_download.is_some()
            || self.received.len() >= MAX_QUEUED_PACKETS
        {
            return false;
        }
        self.inner_read_pending = true;
        true
    }

    fn finish_read(&mut self, now: i64, result: i32, data: &[u8], tos: Tos) -> ReceiveAction {
        self.inner_read_pending = false;
        if result < 0 {
            if result == self.errors.message_too_big {
                self.recoverable_read_error = Some(result);
            } else {
                self.terminal_read_error = Some(result);
            }
            return if self.received.is_empty() {
                ReceiveAction::Deliver
            } else {
                ReceiveAction::Wait
            };
        }

        let packet = ReceivedPacket {
            data: data.to_vec(),
            tos,
            ready_at: now.saturating_add(self.latency_us),
        };
        // Empty datagrams have no link cost but still pay propagation delay.
        if self.throttle_download && result > 0 {
            self.awaiting_download = Some(packet);
            return ReceiveAction::Throttle;
        }
        self.received.push_back(packet);
        ReceiveAction::Deliver
    }

    fn grant_download(&mut self, now: i64) {
        let mut packet = self.awaiting_download.take().expect("pending datagram grant");
        packet.ready_at = now.saturating_add(self.latency_us);
        self.received.push_back(packet);
    }

    fn plan_read(&mut self, now: i64, consume_error: bool) -> ReadPlan {
        if let Some(packet) = self.received.front() {
            let delay_us = packet.ready_at.saturating_sub(now);
            let action = if delay_us > 0 { ReadAction::Timer } else { ReadAction::Copy };
            return ReadPlan { action, delay_us, error: 0 };
        }
        let error = self.terminal_read_error.or(self.recoverable_read_error);
        if let Some(error) = error {
            if consume_error && self.terminal_read_error.is_none() {
                self.recoverable_read_error = None;
            }
            return ReadPlan { action: ReadAction::Error, delay_us: 0, error };
        }
        ReadPlan { action: ReadAction::Wait, delay_us: 0, error: 0 }
    }

    fn copy_packet(&mut self, dest: &mut [u8]) -> i32 {
        let packet = self.received.pop_front().expect("ready datagram");
        self.last_tos = packet.tos;
        if packet.data.len() > dest.len() {
            return self.errors.message_too_big;
        }
        dest[..packet.data.len()].copy_from_slice(&packet.data);
        i32::try_from(packet.data.len()).expect("datagram length")
    }

    fn last_tos(&self) -> Tos {
        self.last_tos
    }

    fn write_passthrough(&self) -> bool {
        self.write_passthrough
    }

    fn plan_write(&self) -> WritePlan {
        if !self.connected {
            let error =
                if self.write_error == 0 { self.errors.disconnected } else { self.write_error };
            return WritePlan { action: WriteAction::Error, error };
        }
        let action = if self.write_passthrough {
            WriteAction::Passthrough
        } else if self.send_deadlines.len() >= MAX_QUEUED_SEND_PACKETS {
            WriteAction::Drop
        } else {
            WriteAction::Queue
        };
        WritePlan { action, error: 0 }
    }

    fn queue_send(&mut self, now: i64) {
        if self.throttle_upload {
            self.send_deadlines.push_back(None);
        } else {
            self.send_deadlines.push_back(Some(now.saturating_add(self.latency_us)));
            self.granted_sends += 1;
        }
    }

    fn grant_upload(&mut self, now: i64) {
        self.send_deadlines[self.granted_sends] = Some(now.saturating_add(self.latency_us));
        self.granted_sends += 1;
    }

    fn next_send_delay(&self, now: i64) -> i64 {
        if self.inner_write_pending {
            return -1;
        }
        self.send_deadlines
            .front()
            .copied()
            .flatten()
            .map_or(-1, |deadline| deadline.saturating_sub(now).max(0))
    }

    fn start_send(&mut self) -> bool {
        if self.inner_write_pending || self.granted_sends == 0 {
            return false;
        }
        self.send_deadlines.pop_front();
        self.granted_sends -= 1;
        self.inner_write_pending = true;
        true
    }

    fn finish_send(&mut self, result: i32) -> bool {
        self.inner_write_pending = false;
        if result < 0
            && result != self.errors.message_too_big
            && result != self.errors.no_buffer_space
        {
            self.connected = false;
            self.write_error = result;
            self.send_deadlines.clear();
            self.granted_sends = 0;
            return false;
        }
        true
    }
}
