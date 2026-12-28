// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! The byte streams of a memory-cache entry. The native backend still owns
//! the shared storage budget, LRU entries and lifetime of public handles.

#[allow(dead_code)]
#[path = "../base/net_error_rust_ids.rs"]
mod errors;

use errors::{ERR_FAILED, ERR_INVALID_ARGUMENT};

#[cxx::bridge(namespace = "disk_cache::memory_entry")]
mod ffi {
    extern "Rust" {
        type Streams;
        fn new_streams() -> Box<Streams>;
        fn bytes(self: &Streams, index: i32) -> i32;
        fn total_bytes(self: &Streams) -> i32;
        fn read_len(self: &Streams, index: i32, offset: i32, length: i32) -> i32;
        fn read_bytes(self: &Streams, index: i32, offset: i32, count: i32) -> &[u8];
        fn validate_write(
            index: i32,
            offset: i32,
            length: i32,
            max_size: i32,
            has_buffer: bool,
        ) -> i32;
        fn overwrite(
            self: &mut Streams,
            index: i32,
            offset: i32,
            source: &[u8],
            truncate: bool,
        ) -> i32;
        fn resize_after_overwrite(self: &mut Streams, index: i32, offset: i32, source: &[u8]);
        fn compact_body(self: &mut Streams);
    }
}

pub struct Streams([Vec<u8>; 3]);

fn new_streams() -> Box<Streams> {
    Box::new(Streams(Default::default()))
}

fn validate_write(index: i32, offset: i32, length: i32, max_size: i32, has_buffer: bool) -> i32 {
    if !(0..3).contains(&index) || offset < 0 || length < 0 || (!has_buffer && length != 0) {
        return ERR_INVALID_ARGUMENT;
    }
    if offset.checked_add(length).is_none_or(|end| end > max_size) {
        return ERR_FAILED;
    }
    0
}

impl Streams {
    fn bytes(&self, index: i32) -> i32 {
        self.0[index as usize].len() as i32
    }

    fn total_bytes(&self) -> i32 {
        self.0.iter().fold(0_i32, |total, stream| total.wrapping_add(stream.len() as i32))
    }

    fn read_len(&self, index: i32, offset: i32, length: i32) -> i32 {
        if !(0..3).contains(&index) || offset < 0 || length < 0 {
            return ERR_INVALID_ARGUMENT;
        }
        length.min((self.bytes(index) - offset).max(0))
    }

    fn read_bytes(&self, index: i32, offset: i32, count: i32) -> &[u8] {
        let start = offset as usize;
        &self.0[index as usize][start..start + count as usize]
    }

    fn overwrite(&mut self, index: i32, offset: i32, source: &[u8], truncate: bool) -> i32 {
        let stream = &mut self.0[index as usize];
        let offset = offset as usize;
        let overwrite = stream.len().saturating_sub(offset).min(source.len());
        if overwrite != 0 {
            stream[offset..offset + overwrite].copy_from_slice(&source[..overwrite]);
        }
        // Existing bytes are committed before the native storage admission
        // check. If growth is denied they remain overwritten.
        let delta = (offset + source.len()) as i32 - stream.len() as i32;
        if truncate {
            delta
        } else {
            delta.max(0)
        }
    }

    fn resize_after_overwrite(&mut self, index: i32, offset: i32, source: &[u8]) {
        let stream = &mut self.0[index as usize];
        let offset = offset as usize;
        let end = offset + source.len();
        if end <= stream.len() {
            stream.truncate(end);
        } else {
            if offset > stream.len() {
                stream.resize(offset, 0);
            }
            stream.extend_from_slice(&source[stream.len() - offset..]);
        }
    }

    fn compact_body(&mut self) {
        self.0[1].shrink_to_fit();
        self.0[2].shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_growth_retains_only_the_overwrite() {
        let mut streams = new_streams();
        assert_eq!(streams.overwrite(1, 0, b"abcd", false), 4);
        streams.resize_after_overwrite(1, 0, b"abcd");
        assert_eq!(streams.overwrite(1, 2, b"XYZ", false), 1);
        assert_eq!(streams.read_bytes(1, 0, 4), b"abXY");
    }

    #[test]
    fn extends_holes_and_truncates_even_for_empty_writes() {
        let mut streams = new_streams();
        assert_eq!(streams.overwrite(1, 3, b"z", false), 4);
        streams.resize_after_overwrite(1, 3, b"z");
        let mut dest = [0; 4];
        streams.read_into(1, 0, &mut dest);
        assert_eq!(&dest, b"\0\0\0z");
        assert_eq!(streams.overwrite(1, 2, b"", false), 0);
        assert_eq!(streams.overwrite(1, 2, b"", true), -2);
        streams.resize_after_overwrite(1, 2, b"");
        assert_eq!(streams.read_len(1, 1, i32::MAX), 1);
        assert_eq!(streams.total_bytes(), 2);
    }

    #[test]
    fn lengths_validate_before_access() {
        assert_eq!(validate_write(3, 0, 0, 64, false), ERR_INVALID_ARGUMENT);
        assert_eq!(validate_write(0, 0, 1, 64, false), ERR_INVALID_ARGUMENT);
        assert_eq!(validate_write(0, i32::MAX, 1, i32::MAX, true), ERR_FAILED);
        assert_eq!(validate_write(0, 64, 0, 64, false), 0);
    }
}
