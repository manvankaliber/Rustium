// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Owns inflater input chunks and output ring. The native zlib stream is the
// sole borrower of a writable output tail between tail() and advance_tail();
// input and output are separate boxes so consuming output never aliases a
// borrowed input chunk. No Rust borrow crosses a native callback.
#[cxx::bridge(namespace = "net::websocket_inflater")]
mod ffi {
    extern "Rust" {
        type Input;
        fn new_input(capacity: usize) -> Box<Input>;
        fn empty(self: &Input) -> bool;
        fn push(self: &mut Input, bytes: &[u8]);
        fn top(self: &Input) -> &[u8];
        fn consume(self: &mut Input, size: usize);

        type Output;
        fn new_output(capacity: usize) -> Box<Output>;
        fn size(self: &Output) -> usize;
        fn tail(self: &mut Output) -> &mut [u8];
        fn advance_tail(self: &mut Output, count: usize);
        fn read(self: &mut Output, destination: &mut [u8]);
        fn finish_tail() -> &'static [u8];
    }
}
use std::collections::VecDeque;

pub struct Input {
    capacity: usize,
    head: usize,
    chunks: VecDeque<Vec<u8>>,
}
fn new_input(capacity: usize) -> Box<Input> {
    assert!(capacity > 0);
    Box::new(Input { capacity, head: 0, chunks: VecDeque::new() })
}
impl Input {
    fn empty(&self) -> bool {
        self.chunks.is_empty()
    }
    fn push(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.chunks.back().is_none_or(|last| last.len() == self.capacity) {
                self.chunks.push_back(Vec::with_capacity(self.capacity));
            }
            let last = self.chunks.back_mut().expect("chunk exists");
            let take = bytes.len().min(self.capacity - last.len());
            last.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
        }
    }
    fn top(&self) -> &[u8] {
        &self.chunks.front().expect("nonempty input")[self.head..]
    }
    fn consume(&mut self, size: usize) {
        let first = self.chunks.front().expect("nonempty input");
        assert!(size <= first.len() - self.head);
        self.head += size;
        if self.head == first.len() {
            self.chunks.pop_front();
            self.head = 0;
        }
    }
}

pub struct Output {
    capacity: usize,
    data: Vec<u8>,
    head: usize,
    tail: usize,
}
fn new_output(capacity: usize) -> Box<Output> {
    assert!(capacity > 0);
    Box::new(Output {
        capacity,
        data: vec![0; capacity.checked_add(1).expect("capacity")],
        head: 0,
        tail: 0,
    })
}
impl Output {
    fn size(&self) -> usize {
        self.tail.wrapping_add(self.data.len()).wrapping_sub(self.head) % self.data.len()
    }
    fn tail(&mut self) -> &mut [u8] {
        let length = (self.capacity - self.size()).min(self.data.len() - self.tail);
        &mut self.data[self.tail..self.tail + length]
    }
    fn advance_tail(&mut self, count: usize) {
        assert!(count <= self.capacity - self.size());
        self.tail = (self.tail + count) % self.data.len();
    }
    fn read(&mut self, destination: &mut [u8]) {
        assert!(destination.len() <= self.size());
        let first = destination.len().min(self.data.len() - self.head);
        destination[..first].copy_from_slice(&self.data[self.head..self.head + first]);
        let second = destination.len() - first;
        destination[first..].copy_from_slice(&self.data[..second]);
        self.head = (self.head + destination.len()) % self.data.len();
    }
}
fn finish_tail() -> &'static [u8] {
    &[0, 0, 0xff, 0xff]
}

#[cfg(test)]
mod tests {
    use super::*;
    fn write(o: &mut Output, bytes: &[u8]) {
        let mut left = bytes;
        while !left.is_empty() {
            let n;
            {
                let tail = o.tail();
                n = tail.len().min(left.len());
                assert!(n > 0);
                tail[..n].copy_from_slice(&left[..n]);
            }
            o.advance_tail(n);
            left = &left[n..];
        }
    }
    #[test]
    fn ring_wrap_full_empty_and_reuse() {
        let mut o = new_output(3);
        write(&mut o, b"abc");
        assert_eq!(o.size(), 3);
        assert!(o.tail().is_empty());
        let mut first = [0; 2];
        o.read(&mut first);
        assert_eq!(&first, b"ab");
        write(&mut o, b"de");
        let mut remaining = [0; 3];
        o.read(&mut remaining);
        assert_eq!(&remaining, b"cde");
        assert_eq!(o.size(), 0);
        write(&mut o, b"z");
        let mut last = [0];
        o.read(&mut last);
        assert_eq!(&last, b"z");
    }
    #[test]
    fn input_partial_chunks_and_reuse() {
        let mut q = new_input(3);
        q.push(b"ab");
        q.consume(1);
        q.push(b"cdefg");
        assert_eq!(q.top(), b"bc");
        q.consume(2);
        assert_eq!(q.top(), b"def");
        q.consume(1);
        assert_eq!(q.top(), b"ef");
        q.consume(2);
        assert_eq!(q.top(), b"g");
        q.consume(1);
        assert!(q.empty());
        q.push(b"xy");
        assert_eq!(q.top(), b"xy");
    }
    #[test]
    fn finish_marker_is_exact() {
        assert_eq!(finish_tail(), &[0,0,0xff,0xff]);
    }
}
