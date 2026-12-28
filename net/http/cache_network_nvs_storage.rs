// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Stable journal framing and background snapshot scheduling. File handles,
//! threading, and native Pickle payload decoding remain in C++.

#[cxx::bridge(namespace = "net::cache_nvs_storage")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum FrameKind {
        End,
        Record,
        Corrupt,
    }

    struct Frame {
        kind: FrameKind,
        length: usize,
    }

    extern "Rust" {
        type Journal;
        fn new_journal(magic_size: usize, snapshot_size: usize, minimum: usize) -> Box<Journal>;
        fn failed(self: &Journal) -> bool;
        fn fail(self: &mut Journal);
        fn appended(self: &mut Journal, bytes: usize) -> bool;
        fn begin_snapshot(self: &mut Journal, bytes: usize) -> bool;
        fn snapshot_written(self: &mut Journal);
        fn frame(pickle: &[u8]) -> Vec<u8>;
        fn next_frame(bytes: &[u8]) -> Frame;
    }
}

pub struct Journal {
    magic_size: usize,
    size: usize,
    snapshot_size: usize,
    minimum: usize,
    failed: bool,
    requested_snapshot: bool,
}

fn new_journal(magic_size: usize, snapshot_size: usize, minimum: usize) -> Box<Journal> {
    Box::new(Journal {
        magic_size,
        size: magic_size,
        snapshot_size,
        minimum,
        failed: false,
        requested_snapshot: false,
    })
}

impl Journal {
    fn failed(&self) -> bool {
        self.failed
    }

    fn fail(&mut self) {
        assert!(!self.failed);
        self.failed = true;
    }

    fn appended(&mut self, bytes: usize) -> bool {
        self.size = self.size.wrapping_add(bytes);
        if self.size > self.snapshot_size.max(self.minimum) && !self.requested_snapshot {
            self.requested_snapshot = true;
            return true;
        }
        false
    }

    fn begin_snapshot(&mut self, bytes: usize) -> bool {
        if self.failed {
            return false;
        }
        self.requested_snapshot = false;
        self.snapshot_size = bytes;
        true
    }

    fn snapshot_written(&mut self) {
        self.size = self.magic_size;
    }
}

fn frame(pickle: &[u8]) -> Vec<u8> {
    let length = u32::try_from(pickle.len()).expect("oversized cache journal frame");
    let mut result = Vec::with_capacity(4 + pickle.len());
    result.extend_from_slice(&length.to_le_bytes());
    result.extend_from_slice(pickle);
    result
}

fn next_frame(bytes: &[u8]) -> ffi::Frame {
    use ffi::FrameKind;
    if bytes.is_empty() {
        return ffi::Frame { kind: FrameKind::End, length: 0 };
    }
    let Some(prefix) = bytes.first_chunk::<4>() else {
        return ffi::Frame { kind: FrameKind::Corrupt, length: 0 };
    };
    let length = u32::from_le_bytes(*prefix) as usize;
    if length > bytes.len() - 4 {
        return ffi::Frame { kind: FrameKind::Corrupt, length: 0 };
    }
    ffi::Frame { kind: FrameKind::Record, length }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffi::FrameKind;

    #[test]
    fn framing_keeps_little_endian_and_reports_truncated_tail() {
        assert_eq!(frame(b"abc"), [3, 0, 0, 0, b'a', b'b', b'c']);
        assert_eq!(next_frame(&[]).kind, FrameKind::End);
        assert_eq!(next_frame(&[3, 0, 0]).kind, FrameKind::Corrupt);
        assert_eq!(next_frame(&[3, 0, 0, 0, b'a']).kind, FrameKind::Corrupt);
        assert_eq!(next_frame(&[0, 0, 0, 0]).kind, FrameKind::Record);
        assert_eq!(next_frame(&frame(b"abc")).length, 3);
    }

    #[test]
    fn reclaims_space_after_snapshot_and_stops_after_failure() {
        let mut journal = new_journal(4, 8, 12);
        assert!(!journal.appended(8));
        assert!(journal.appended(1));
        assert!(!journal.appended(8));
        assert!(journal.begin_snapshot(100));
        journal.snapshot_written();
        assert!(!journal.appended(96));
        assert!(journal.appended(1));
        journal.fail();
        assert!(journal.failed());
        assert!(!journal.begin_snapshot(50));
    }
}
