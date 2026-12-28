// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::{HashMap, VecDeque};

#[cxx::bridge(namespace = "net::socket_shaping")]
mod ffi {
    struct Pull {
        bytes: i32,
        space_available: bool,
        schedule: bool,
    }

    extern "Rust" {
        type Buffer;
        fn new_buffer(capacity: usize) -> Box<Buffer>;
        fn bdp_capacity(rate: u64, latency_seconds: f64, fallback: usize, minimum: usize) -> usize;
        fn capacity(self: &Buffer) -> usize;
        fn buffered(self: &Buffer) -> usize;
        fn free_space(self: &Buffer) -> usize;
        fn push(self: &mut Buffer, data: &[u8], datagram: bool, available_at: i64) -> i32;
        fn plan_pull(self: &Buffer, maximum: usize, datagram: bool, now: i64) -> Pull;
        fn front(self: &Buffer) -> &[u8];
        fn consume(self: &mut Buffer, count: usize);
        fn ready_bytes(self: &Buffer, now: i64, maximum: usize) -> usize;
        // -1 represents no pending timer; zero represents an immediate task.
        fn buffer_wait(self: &Buffer, now: i64) -> i64;
        fn generation(self: &Buffer) -> u64;
        fn reset(self: &mut Buffer);

        type Bucket;
        fn new_bucket(rate: u64, burst_seconds: f64) -> Box<Bucket>;
        fn rate(self: &Bucket) -> u64;
        fn enqueue(self: &mut Bucket, bytes: i32, now: i64) -> u64;
        fn cancel(self: &mut Bucket, id: u64) -> bool;
        fn processing(self: &Bucket) -> bool;
        fn start_drain(self: &mut Bucket, now: i64);
        fn end_drain(self: &mut Bucket);
        fn pop_cancelled(self: &mut Bucket) -> u64;
        fn admit(self: &mut Bucket) -> u64;
        // -1 represents an empty queue. C++ converts positive seconds to a
        // TimeDelta, including Chromium's rounding and saturation rules.
        fn bucket_wait(self: &mut Bucket, now: i64) -> f64;
    }
}

struct Chunk {
    data: Vec<u8>,
    offset: usize,
    available_at: i64,
}

pub struct Buffer {
    chunks: VecDeque<Chunk>,
    buffered: usize,
    capacity: usize,
    generation: u64,
}

fn new_buffer(capacity: usize) -> Box<Buffer> {
    Box::new(Buffer { chunks: VecDeque::new(), buffered: 0, capacity, generation: 0 })
}

fn bdp_capacity(rate: u64, latency_seconds: f64, fallback: usize, minimum: usize) -> usize {
    if rate == 0 || latency_seconds <= 0.0 {
        return fallback;
    }
    let bdp = rate as f64 * 2.0 * latency_seconds;
    minimum.max((2.0 * bdp) as usize)
}

impl Buffer {
    fn capacity(&self) -> usize {
        self.capacity
    }
    fn buffered(&self) -> usize {
        self.buffered
    }
    fn free_space(&self) -> usize {
        self.capacity - self.buffered
    }
    fn push(&mut self, data: &[u8], datagram: bool, available_at: i64) -> i32 {
        if datagram && data.len() > self.capacity {
            return crate::errors::ERR_MSG_TOO_BIG;
        }
        let count = self.free_space().min(data.len());
        if count == 0 || (datagram && count < data.len()) {
            return 0;
        }
        let result = i32::try_from(count).expect("socket byte count exceeds int");
        self.chunks.push_back(Chunk { data: data[..count].to_vec(), offset: 0, available_at });
        self.buffered += count;
        result
    }

    // IOBuffer destinations can be uninitialized. Compute the exact copy
    // length here and let the adapter write only the selected prefix.
    fn plan_pull(&self, maximum: usize, datagram: bool, now: i64) -> ffi::Pull {
        let mut result = ffi::Pull { bytes: 0, space_available: false, schedule: false };
        if maximum == 0 || self.chunks.is_empty() {
            return result;
        }
        let mut count = 0;
        for chunk in &self.chunks {
            if now < chunk.available_at {
                break;
            }
            let remaining = chunk.data.len() - chunk.offset;
            if datagram && remaining > maximum {
                result.bytes = crate::errors::ERR_MSG_TOO_BIG;
                return result;
            }
            count += remaining.min(maximum - count);
            if datagram || count == maximum {
                break;
            }
        }
        result.bytes = i32::try_from(count).expect("socket byte count exceeds int");
        result.space_available = count != 0 && self.free_space() == 0;
        result.schedule = true;
        result
    }
    fn front(&self) -> &[u8] {
        let chunk = self.chunks.front().expect("pull requires a front chunk");
        &chunk.data[chunk.offset..]
    }
    fn consume(&mut self, count: usize) {
        let chunk = self.chunks.front_mut().expect("pull requires a front chunk");
        assert!(count > 0 && count <= chunk.data.len() - chunk.offset);
        chunk.offset += count;
        self.buffered -= count;
        if chunk.offset == chunk.data.len() {
            self.chunks.pop_front();
        }
    }
    fn ready_bytes(&self, now: i64, maximum: usize) -> usize {
        self.chunks
            .front()
            .filter(|front| now >= front.available_at)
            .map_or(0, |front| maximum.min(front.data.len() - front.offset))
    }
    fn buffer_wait(&self, now: i64) -> i64 {
        self.chunks.front().map_or(-1, |front| {
            if front.available_at <= now {
                0
            } else if front.available_at == i64::MAX || now == i64::MIN {
                i64::MAX
            } else {
                front.available_at.saturating_sub(now)
            }
        })
    }
    fn generation(&self) -> u64 {
        self.generation
    }
    fn reset(&mut self) {
        self.chunks.clear();
        self.buffered = 0;
        self.generation = self.generation.wrapping_add(1);
    }
}

pub struct Bucket {
    pending: VecDeque<u64>,
    // Missing byte counts are cancellation tombstones. Keep tombstones in the
    // FIFO until they reach the front, just like live native callback entries.
    live: HashMap<u64, i32>,
    next_id: u64,
    rate: u64,
    burst: f64,
    tokens: f64,
    last: i64,
    processing: bool,
}

fn new_bucket(rate: u64, burst_seconds: f64) -> Box<Bucket> {
    let burst = rate as f64 * burst_seconds;
    Box::new(Bucket {
        pending: VecDeque::new(),
        live: HashMap::new(),
        next_id: 0,
        rate,
        burst,
        tokens: burst,
        last: 0,
        processing: false,
    })
}

impl Bucket {
    fn rate(&self) -> u64 {
        self.rate
    }
    fn refill(&mut self, now: i64) {
        if self.last == 0 {
            self.last = now;
            return;
        }
        if now > self.last {
            let micros = now.saturating_sub(self.last);
            let seconds = if micros == i64::MAX || now == i64::MAX || self.last == i64::MIN {
                f64::INFINITY
            } else {
                micros as f64 / 1_000_000.0
            };
            self.tokens += self.rate as f64 * seconds;
            if self.pending.is_empty() && self.tokens > self.burst {
                self.tokens = self.burst;
            }
            self.last = now;
        }
    }
    fn enqueue(&mut self, bytes: i32, now: i64) -> u64 {
        self.refill(now);
        self.next_id = self.next_id.checked_add(1).expect("socket request id exhausted");
        self.live.insert(self.next_id, bytes);
        self.pending.push_back(self.next_id);
        self.next_id
    }
    fn cancel(&mut self, id: u64) -> bool {
        self.live.remove(&id);
        !self.processing
    }
    fn processing(&self) -> bool {
        self.processing
    }
    fn start_drain(&mut self, now: i64) {
        self.refill(now);
        self.processing = true;
    }
    fn end_drain(&mut self) {
        self.processing = false;
    }
    fn pop_cancelled(&mut self) -> u64 {
        match self.pending.front() {
            Some(id) if !self.live.contains_key(id) => self.pending.pop_front().unwrap(),
            _ => 0,
        }
    }
    fn admit(&mut self) -> u64 {
        let Some(&id) = self.pending.front() else { return 0 };
        let Some(&bytes) = self.live.get(&id) else { return 0 };
        if self.tokens < f64::from(bytes) {
            return 0;
        }
        self.tokens -= f64::from(bytes);
        self.pending.pop_front();
        self.live.remove(&id);
        id
    }
    fn bucket_wait(&mut self, now: i64) -> f64 {
        let Some(&id) = self.pending.front() else { return -1.0 };
        let bytes = self.live[&id];
        self.refill(now);
        let deficit = f64::from(bytes) - self.tokens;
        if deficit > 0.0 {
            deficit / self.rate as f64
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_datagrams_and_stream_partial_consumption_preserve_capacity() {
        let mut b = new_buffer(5);
        assert_eq!(b.push(b"123456", true, 1), crate::errors::ERR_MSG_TOO_BIG);
        assert_eq!(b.push(b"123", true, 5), 3);
        assert_eq!(b.push(b"456", true, 5), 0);
        assert_eq!(b.push(b"456", false, 8), 2);
        assert_eq!(b.buffer_wait(4), 1);
        assert_eq!(b.plan_pull(5, false, 4).bytes, 0);
        assert_eq!(b.plan_pull(2, true, 5).bytes, crate::errors::ERR_MSG_TOO_BIG);
        assert_eq!(b.front(), b"123");
        let p = b.plan_pull(5, true, 8);
        assert_eq!(p.bytes, 3);
        assert!(p.space_available);
        b.consume(2);
        assert_eq!(b.front(), b"3");
        assert_eq!(b.plan_pull(4, false, 7).bytes, 1);
        assert_eq!(b.plan_pull(4, false, 8).bytes, 3);
        b.consume(1);
        assert_eq!(b.front(), b"45");
        assert!(!b.plan_pull(1, false, 8).space_available);
        let before = b.generation();
        b.reset();
        assert_ne!(before, b.generation());
        assert_eq!(b.buffer_wait(8), -1);
        assert_eq!(b.free_space(), 5);
    }

    #[test]
    fn cancellation_unblocks_followers_without_spending_tokens() {
        let mut b = new_bucket(1000, 0.1);
        let slow = b.enqueue(500, 1);
        let fast = b.enqueue(100, 1);
        assert_eq!(b.bucket_wait(1), 0.4);
        assert!(b.cancel(slow));
        assert_eq!(b.pop_cancelled(), slow);
        assert_eq!(b.bucket_wait(1), 0.0);
        b.start_drain(1);
        assert_eq!(b.admit(), fast);
        let late = b.enqueue(1, 1);
        assert!(!b.cancel(late));
        assert_eq!(b.pop_cancelled(), late);
        b.end_drain();
        assert_eq!(b.bucket_wait(1), -1.0);
    }

    #[test]
    fn idle_refill_is_bounded_but_an_active_request_can_exceed_the_burst() {
        let mut b = new_bucket(100, 1.0);
        let first = b.enqueue(300, 10);
        assert_eq!(b.bucket_wait(10), 2.0);
        b.start_drain(2_000_010);
        assert_eq!(b.admit(), first);
        b.end_drain();
        b.enqueue(200, 30_000_010);
        assert_eq!(b.bucket_wait(30_000_010), 1.0);
        assert_eq!(bdp_capacity(0, 0.5, 200, 20), 200);
        assert_eq!(bdp_capacity(10, 0.1, 200, 20), 20);
        assert_eq!(bdp_capacity(1000, 0.25, 200, 20), 1000);
        assert_eq!(bdp_capacity(u64::MAX, f64::INFINITY, 200, 20), usize::MAX);
    }
}
