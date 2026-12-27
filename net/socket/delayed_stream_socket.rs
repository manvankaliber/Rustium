// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::VecDeque;

#[cxx::bridge(namespace = "net::delayed_stream_socket")]
mod ffi {
    struct TimerPlan {
        delay_us: i64,
        notify: bool,
    }

    struct Transfer {
        bytes: i32,
        space_available: bool,
    }

    enum ReadAction {
        Wait,
        Copy,
        Complete,
        Throttle,
    }

    struct ReadPlan {
        action: ReadAction,
        value: i32,
    }

    enum WriteAction {
        Wait,
        Submit,
        Throttle,
        Complete,
        Fail,
        Drain,
    }

    struct WritePlan {
        action: WriteAction,
        value: i32,
        chunk_size: i32,
        offset: i32,
        annotation: i32,
        space_available: bool,
    }

    extern "Rust" {
        type Pipeline;
        fn new_pipeline(
            rtt_us: i64,
            download_rate: u64,
            upload_rate: u64,
            throttle_download: bool,
            throttle_upload: bool,
        ) -> Box<Pipeline>;
        fn disconnect(self: &mut Pipeline);
        fn begin_connect(self: &mut Pipeline) -> bool;
        fn finish_connect(self: &mut Pipeline);
        fn connect_pending(self: &Pipeline) -> bool;
        fn note_result(self: &mut Pipeline, result: i32);
        fn was_used(self: &Pipeline) -> bool;
        fn read_passthrough(self: &Pipeline) -> bool;
        fn write_passthrough(self: &Pipeline) -> bool;
        fn connect_delay(self: &Pipeline, elapsed_us: i64) -> i64;
        fn timer_plan(self: &Pipeline, upload: bool, now: i64, fired: bool) -> TimerPlan;
        fn download_empty(self: &Pipeline) -> bool;
        fn start_inner_read(self: &mut Pipeline, limit: usize, allow_while_throttled: bool) -> i32;
        fn finish_inner_read(self: &mut Pipeline, now: i64, result: i32, data: &[u8]) -> bool;
        fn plan_read(
            self: &mut Pipeline,
            now: i64,
            max_bytes: i32,
            readiness_only: bool,
            pending: bool,
        ) -> ReadPlan;
        fn pull_download(self: &mut Pipeline, now: i64, dest: &mut [u8]) -> Transfer;
        fn grant_download(self: &mut Pipeline, bytes: i32);
        fn cancel_download(self: &mut Pipeline);
        fn push_upload(self: &mut Pipeline, now: i64, data: &[u8], annotation: i32) -> i32;
        fn prepare_upload(self: &mut Pipeline, now: i64, dest: &mut [u8], grant: i32) -> WritePlan;
        fn finish_inner_write(
            self: &mut Pipeline,
            result: i32,
            pending_bytes: i32,
            closed_error: i32,
        ) -> WritePlan;
    }
}

use ffi::{ReadAction, ReadPlan, TimerPlan, Transfer, WriteAction, WritePlan};

struct Chunk {
    bytes: Vec<u8>,
    offset: usize,
    available_at: i64,
    annotation: i32,
}

struct Buffer {
    chunks: VecDeque<Chunk>,
    bytes: usize,
    capacity: usize,
}

impl Buffer {
    fn new(rate: u64, latency_us: i64) -> Self {
        // The capacity is two bandwidth-delay products, with RTT = 2 * latency.
        let capacity = if rate == 0 || latency_us == 0 {
            2 * 1024 * 1024
        } else {
            let latency_seconds = if latency_us == i64::MAX {
                f64::INFINITY
            } else {
                latency_us as f64 / 1_000_000.0
            };
            let bdp = rate as f64 * 2.0 * latency_seconds;
            ((2.0 * bdp) as usize).max(16 * 1024)
        };
        Self { chunks: VecDeque::new(), bytes: 0, capacity }
    }

    fn push(&mut self, data: &[u8], available_at: i64, annotation: i32) -> i32 {
        let accepted = data.len().min(self.capacity - self.bytes);
        if accepted != 0 {
            self.chunks.push_back(Chunk {
                bytes: data[..accepted].to_vec(),
                offset: 0,
                available_at,
                annotation,
            });
            self.bytes += accepted;
        }
        i32::try_from(accepted).expect("socket buffer length")
    }

    fn ready_front(&self, now: i64) -> Option<&Chunk> {
        self.chunks.front().filter(|front| now >= front.available_at)
    }

    fn pull(&mut self, now: i64, dest: &mut [u8]) -> Transfer {
        let was_full = self.bytes == self.capacity;
        let mut copied = 0;
        while copied < dest.len() {
            let Some(front) = self.chunks.front_mut() else { break };
            if now < front.available_at {
                break;
            }
            let len = (front.bytes.len() - front.offset).min(dest.len() - copied);
            dest[copied..copied + len]
                .copy_from_slice(&front.bytes[front.offset..front.offset + len]);
            copied += len;
            front.offset += len;
            if front.offset == front.bytes.len() {
                self.chunks.pop_front();
            }
        }
        self.bytes -= copied;
        Transfer {
            bytes: i32::try_from(copied).expect("socket buffer length"),
            space_available: was_full && copied != 0,
        }
    }

    fn clear(&mut self) {
        self.chunks.clear();
        self.bytes = 0;
    }
}

#[derive(Default)]
struct InnerWrite {
    size: i32,
    offset: i32,
    annotation: i32,
}

pub struct Pipeline {
    rtt_us: i64,
    latency_us: i64,
    throttle_download: bool,
    throttle_upload: bool,
    connect_pending: bool,
    disconnected: bool,
    was_used: bool,
    download: Buffer,
    upload: Buffer,
    inner_read_pending: bool,
    read_end: Option<i32>,
    download_request: bool,
    download_grant: i32,
    upload_request: bool,
    inner_write: InnerWrite,
}

fn new_pipeline(
    rtt_us: i64,
    download_rate: u64,
    upload_rate: u64,
    throttle_download: bool,
    throttle_upload: bool,
) -> Box<Pipeline> {
    let latency_us = if rtt_us == i64::MAX { i64::MAX } else { rtt_us / 2 };
    assert!(latency_us >= 0);
    Box::new(Pipeline {
        rtt_us,
        latency_us,
        throttle_download,
        throttle_upload,
        connect_pending: false,
        disconnected: false,
        was_used: false,
        download: Buffer::new(download_rate, latency_us),
        upload: Buffer::new(upload_rate, latency_us),
        inner_read_pending: false,
        read_end: None,
        download_request: false,
        download_grant: 0,
        upload_request: false,
        inner_write: InnerWrite::default(),
    })
}

impl WritePlan {
    fn new(action: WriteAction, value: i32) -> Self {
        Self { action, value, chunk_size: 0, offset: 0, annotation: 0, space_available: false }
    }
}

impl Pipeline {
    fn disconnect(&mut self) {
        self.connect_pending = false;
        self.disconnected = true;
        self.download.clear();
        self.upload.clear();
        self.inner_read_pending = false;
        self.read_end = None;
        self.cancel_download();
        self.upload_request = false;
        self.inner_write = InnerWrite::default();
    }

    fn begin_connect(&mut self) -> bool {
        assert!(!self.connect_pending);
        if self.disconnected {
            self.was_used = false;
            self.disconnected = false;
        }
        self.connect_pending = self.rtt_us > 0;
        self.connect_pending
    }

    fn finish_connect(&mut self) {
        self.connect_pending = false;
    }

    fn connect_pending(&self) -> bool {
        self.connect_pending
    }

    fn note_result(&mut self, result: i32) {
        self.was_used |= result > 0;
    }

    fn was_used(&self) -> bool {
        self.was_used
    }

    fn read_passthrough(&self) -> bool {
        self.rtt_us <= 0 && !self.throttle_download
    }

    fn write_passthrough(&self) -> bool {
        self.rtt_us <= 0 && !self.throttle_upload
    }

    fn connect_delay(&self, elapsed_us: i64) -> i64 {
        if self.rtt_us == i64::MAX {
            return i64::MAX;
        }
        self.rtt_us.saturating_sub(elapsed_us).max(0)
    }

    fn timer_plan(&self, upload: bool, now: i64, fired: bool) -> TimerPlan {
        let buffer = if upload { &self.upload } else { &self.download };
        let Some(front) = buffer.chunks.front() else {
            return TimerPlan { delay_us: -1, notify: false };
        };
        let delay_us = if front.available_at == i64::MAX {
            i64::MAX
        } else {
            front.available_at.saturating_sub(now).max(0)
        };
        if fired && delay_us == 0 {
            TimerPlan { delay_us: -1, notify: true }
        } else {
            TimerPlan { delay_us, notify: false }
        }
    }

    fn download_empty(&self) -> bool {
        self.download.bytes == 0
    }

    fn start_inner_read(&mut self, limit: usize, allow_while_throttled: bool) -> i32 {
        if self.inner_read_pending
            || self.read_end.is_some()
            || (self.download_request && !allow_while_throttled)
        {
            return 0;
        }
        let size = limit.min(self.download.capacity - self.download.bytes);
        self.inner_read_pending = size != 0;
        i32::try_from(size).expect("inner read length")
    }

    fn finish_inner_read(&mut self, now: i64, result: i32, data: &[u8]) -> bool {
        self.inner_read_pending = false;
        if result <= 0 {
            self.read_end = Some(result);
            return self.download_empty();
        }
        let accepted = self.download.push(data, now.saturating_add(self.latency_us), 0);
        assert_eq!(accepted, result);
        true
    }

    fn plan_read(
        &mut self,
        now: i64,
        max_bytes: i32,
        readiness_only: bool,
        pending: bool,
    ) -> ReadPlan {
        if let Some(front) = self.download.ready_front(now) {
            if !self.throttle_download || self.download_grant > 0 {
                let action =
                    if readiness_only && pending { ReadAction::Complete } else { ReadAction::Copy };
                return ReadPlan { action, value: 0 };
            }
            if pending && !self.download_request {
                let bytes = (front.bytes.len() - front.offset).min(max_bytes as usize);
                self.download_request = true;
                return ReadPlan { action: ReadAction::Throttle, value: bytes as i32 };
            }
        }
        if self.download_empty() {
            if let Some(result) = self.read_end {
                if pending && !readiness_only {
                    self.download_grant = 0;
                }
                return ReadPlan { action: ReadAction::Complete, value: result };
            }
        }
        ReadPlan { action: ReadAction::Wait, value: 0 }
    }

    fn pull_download(&mut self, now: i64, dest: &mut [u8]) -> Transfer {
        let size = if self.throttle_download {
            dest.len().min(self.download_grant as usize)
        } else {
            dest.len()
        };
        let transfer = self.download.pull(now, &mut dest[..size]);
        self.download_grant = (self.download_grant - transfer.bytes).max(0);
        transfer
    }

    fn grant_download(&mut self, bytes: i32) {
        self.download_request = false;
        self.download_grant = bytes;
    }

    fn cancel_download(&mut self) {
        self.download_request = false;
        self.download_grant = 0;
    }

    fn push_upload(&mut self, now: i64, data: &[u8], annotation: i32) -> i32 {
        self.upload.push(data, now.saturating_add(self.latency_us), annotation)
    }

    fn prepare_upload(&mut self, now: i64, dest: &mut [u8], grant: i32) -> WritePlan {
        if grant > 0 {
            self.upload_request = false;
        }
        if self.inner_write.size != 0 || self.upload_request {
            return WritePlan::new(WriteAction::Wait, 0);
        }
        let Some(front) = self.upload.ready_front(now) else {
            return WritePlan::new(WriteAction::Wait, 0);
        };
        let size = dest.len().min(front.bytes.len() - front.offset);
        if self.throttle_upload && grant == 0 {
            self.upload_request = true;
            return WritePlan::new(WriteAction::Throttle, size as i32);
        }
        let size = if grant > 0 { size.min(grant as usize) } else { size };
        // A scratch chunk is always confined to a single caller's annotation.
        let annotation = front.annotation;
        let transfer = self.upload.pull(now, &mut dest[..size]);
        self.inner_write = InnerWrite { size: transfer.bytes, offset: 0, annotation };
        self.submit(transfer.space_available)
    }

    fn submit(&self, space_available: bool) -> WritePlan {
        let chunk = &self.inner_write;
        WritePlan {
            action: WriteAction::Submit,
            value: chunk.size - chunk.offset,
            chunk_size: chunk.size,
            offset: chunk.offset,
            annotation: chunk.annotation,
            space_available,
        }
    }

    fn finish_inner_write(
        &mut self,
        result: i32,
        pending_bytes: i32,
        closed_error: i32,
    ) -> WritePlan {
        let remaining = self.inner_write.size - self.inner_write.offset;
        if result <= 0 {
            self.upload.clear();
            self.inner_write = InnerWrite::default();
            let error = if result == 0 { closed_error } else { result };
            return WritePlan::new(WriteAction::Fail, error);
        }
        if result < remaining {
            self.inner_write.offset += result;
            return self.submit(false);
        }
        self.inner_write = InnerWrite::default();
        if self.upload.bytes == 0 && pending_bytes > 0 {
            return WritePlan::new(WriteAction::Complete, pending_bytes);
        }
        WritePlan::new(WriteAction::Drain, 0)
    }
}
