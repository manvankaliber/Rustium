// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::VecDeque;
use std::mem;

use cxx::{CxxString, UniquePtr};

#[cxx::bridge(namespace = "net::file_net_log_state")]
mod ffi {
    enum EventDestination {
        kDrop,
        kFinal,
        kCurrent,
        kRotate,
    }

    struct EventWritePlan {
        destination: EventDestination,
        // The file index is used only when rotating.
        index: usize,
    }

    extern "Rust" {
        type WriteQueue;
        fn new_write_queue(max_total_size: u64) -> Box<WriteQueue>;
        fn push(self: &mut WriteQueue, event: UniquePtr<CxxString>) -> usize;
        fn drain(self: &mut WriteQueue) -> Box<EventBatch>;

        type EventBatch;
        fn pop_front(self: &mut EventBatch) -> UniquePtr<CxxString>;

        type FileRotation;
        fn new_file_rotation(
            max_total_size: u64,
            file_count: usize,
            has_scratch_directory: bool,
        ) -> Box<FileRotation>;
        fn is_stitchable(self: &FileRotation) -> bool;
        fn prepare_event_write(self: &mut FileRotation) -> EventWritePlan;
        fn record_write(self: &mut FileRotation, bytes_written: usize);
        fn wrote_event_bytes(self: &FileRotation) -> bool;
        fn stitch_indices(self: &FileRotation) -> Vec<usize>;
    }
}

struct WriteQueue {
    pending: VecDeque<UniquePtr<CxxString>>,
    bytes: u64,
    limit: u64,
}

fn new_write_queue(max_total_size: u64) -> Box<WriteQueue> {
    Box::new(WriteQueue {
        pending: VecDeque::new(),
        bytes: 0,
        // Allow enough entries to fill the files even though an individual
        // write may take a file past its soft limit.
        // TODO(dconnol): Very large events can still leave too few queued
        // events to fill all files.
        limit: max_total_size.saturating_mul(2),
    })
}

impl WriteQueue {
    fn push(&mut self, event: UniquePtr<CxxString>) -> usize {
        self.bytes = self.bytes.wrapping_add(event.len() as u64);
        self.pending.push_back(event);
        while self.bytes > self.limit {
            let Some(oldest) = self.pending.pop_front() else {
                break;
            };
            self.bytes = self.bytes.wrapping_sub(oldest.len() as u64);
        }
        self.pending.len()
    }

    fn drain(&mut self) -> Box<EventBatch> {
        self.bytes = 0;
        Box::new(EventBatch(mem::take(&mut self.pending)))
    }
}

struct EventBatch(VecDeque<UniquePtr<CxxString>>);

impl EventBatch {
    fn pop_front(&mut self) -> UniquePtr<CxxString> {
        self.0.pop_front().unwrap_or_else(UniquePtr::null)
    }
}

struct FileRotation {
    file_limit: u64,
    file_count: usize,
    has_scratch_directory: bool,
    // File numbers start at one. Zero means no event file has been opened.
    current_number: usize,
    current_bytes: u64,
    wrote_event_bytes: bool,
}

fn new_file_rotation(
    max_total_size: u64,
    file_count: usize,
    has_scratch_directory: bool,
) -> Box<FileRotation> {
    let file_limit =
        if max_total_size == u64::MAX { u64::MAX } else { max_total_size / file_count as u64 };
    Box::new(FileRotation {
        file_limit,
        file_count,
        has_scratch_directory,
        current_number: 0,
        current_bytes: 0,
        wrote_event_bytes: false,
    })
}

impl FileRotation {
    fn is_stitchable(&self) -> bool {
        self.file_limit != u64::MAX && self.has_scratch_directory
    }

    fn prepare_event_write(&mut self) -> ffi::EventWritePlan {
        use ffi::EventDestination;

        let mut index = 0;
        let destination = if self.file_limit == u64::MAX {
            EventDestination::kFinal
        } else if !self.has_scratch_directory {
            // A write at exactly the limit is still allowed in direct mode.
            if self.current_bytes > self.file_limit {
                EventDestination::kDrop
            } else {
                EventDestination::kFinal
            }
        } else if self.current_number == 0 || self.current_bytes >= self.file_limit {
            self.current_number = self.current_number.wrapping_add(1);
            self.current_bytes = 0;
            index = self.file_index(self.current_number);
            EventDestination::kRotate
        } else {
            EventDestination::kCurrent
        };

        ffi::EventWritePlan { destination, index }
    }

    fn record_write(&mut self, bytes_written: usize) {
        self.wrote_event_bytes |= bytes_written != 0;
        if self.file_limit != u64::MAX {
            self.current_bytes = self.current_bytes.wrapping_add(bytes_written as u64);
        }
    }

    fn wrote_event_bytes(&self) -> bool {
        self.wrote_event_bytes
    }

    fn file_index(&self, number: usize) -> usize {
        debug_assert_ne!(number, 0);
        number.wrapping_sub(1) % self.file_count
    }

    fn stitch_indices(&self) -> Vec<usize> {
        let end = self.current_number.wrapping_add(1);
        let begin = if self.current_number <= self.file_count {
            1
        } else {
            end.wrapping_sub(self.file_count)
        };
        (begin..end).map(|number| self.file_index(number)).collect()
    }
}
