// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Admission to a shared active cache entry. Native transaction and queue
//! resources stay with the entry; actions are applied without a Rust borrow.

#[cxx::bridge(namespace = "net::cache_entry")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum QueueAction {
        Idle,
        DoneHeaders,
        AddToEntry,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum DoneAction {
        Wait,
        Writer,
        Reader,
        WriterToReader,
    }

    extern "Rust" {
        type EntrySchedule;
        fn new_entry_schedule() -> Box<EntrySchedule>;
        fn post_queue(self: &mut EntrySchedule) -> bool;
        fn begin_queue(
            self: &mut EntrySchedule,
            done: bool,
            can_process_done: bool,
            add_pending: bool,
        ) -> QueueAction;
        fn begin_headers(self: &mut EntrySchedule) -> bool;
        fn end_headers(self: &mut EntrySchedule);
        fn finish_headers(write: bool, has_writers: bool, has_readers: bool) -> bool;
        fn join_pattern(get: bool, partial: bool, read_only: bool, too_big: bool) -> u8;
        fn done_action(
            writing: bool,
            joinable: bool,
            write: bool,
            partial: bool,
            readers: bool,
        ) -> DoneAction;
    }
}

pub struct EntrySchedule {
    queue_posted: bool,
    headers_active: bool,
}

fn new_entry_schedule() -> Box<EntrySchedule> {
    Box::new(EntrySchedule { queue_posted: false, headers_active: false })
}

impl EntrySchedule {
    fn post_queue(&mut self) -> bool {
        !std::mem::replace(&mut self.queue_posted, true)
    }

    fn begin_queue(
        &mut self,
        done: bool,
        can_process_done: bool,
        add_pending: bool,
    ) -> ffi::QueueAction {
        self.queue_posted = false;
        if done && can_process_done {
            ffi::QueueAction::DoneHeaders
        } else if add_pending {
            ffi::QueueAction::AddToEntry
        } else {
            ffi::QueueAction::Idle
        }
    }

    fn begin_headers(&mut self) -> bool {
        !std::mem::replace(&mut self.headers_active, true)
    }

    fn end_headers(&mut self) {
        self.headers_active = false;
    }
}

fn finish_headers(write: bool, has_writers: bool, has_readers: bool) -> bool {
    write && !has_writers && !has_readers
}

// Persisted ParallelWritingPattern values are checked at the bridge.
fn join_pattern(get: bool, partial: bool, read_only: bool, too_big: bool) -> u8 {
    if !get {
        4
    } else if partial {
        3
    } else if read_only {
        5
    } else if too_big {
        7
    } else {
        2
    }
}

fn done_action(
    writing: bool,
    joinable: bool,
    write: bool,
    partial: bool,
    readers: bool,
) -> ffi::DoneAction {
    use ffi::DoneAction;
    if writing {
        if joinable {
            DoneAction::Writer
        } else {
            DoneAction::Wait
        }
    } else if !write {
        DoneAction::Reader
    } else if !partial {
        DoneAction::WriterToReader
    } else if readers {
        DoneAction::Wait
    } else {
        DoneAction::Writer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffi::{DoneAction, QueueAction};

    #[test]
    fn processing_batches_and_prioritizes_done_headers() {
        let mut entry = new_entry_schedule();
        assert!(entry.post_queue());
        assert!(!entry.post_queue());
        assert_eq!(entry.begin_queue(true, true, true), QueueAction::DoneHeaders);
        assert!(entry.post_queue());
        assert_eq!(entry.begin_queue(true, false, true), QueueAction::AddToEntry);
        assert!(entry.begin_headers());
        assert!(!entry.begin_headers());
        entry.end_headers();
        assert!(entry.begin_headers());
    }

    #[test]
    fn partial_writer_must_wait_for_existing_readers_or_exclusive_writer() {
        assert_eq!(done_action(false, false, true, true, true), DoneAction::Wait);
        assert_eq!(done_action(false, false, true, true, false), DoneAction::Writer);
        assert_eq!(done_action(true, false, true, false, false), DoneAction::Wait);
        assert_eq!(done_action(false, false, true, false, true), DoneAction::WriterToReader);
    }
}
