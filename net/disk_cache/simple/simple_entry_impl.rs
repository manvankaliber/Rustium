// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::VecDeque;

#[cxx::bridge(namespace = "net::simple_entry_impl")]
mod ffi {
    enum State {
        Uninitialized,
        Ready,
        IoPending,
        Failure,
    }

    enum OperationKind {
        Open,
        Create,
        OpenOrCreate,
        Close,
        Read,
        Write,
        ReadSparse,
        WriteSparse,
        GetAvailableRange,
        Doom,
    }

    struct Operation {
        kind: OperationKind,
        stream: i32,
        offset: i64,
        length: i32,
        truncate: bool,
        index_state: i32,
        needs_callback: bool,
    }

    enum CreationAction {
        OpenExisting,
        Fail,
        StartIo,
    }

    enum WriteDispatch {
        Inline,
        Optimistic,
        Queue,
    }

    enum IoPath {
        Fail,
        Empty,
        Memory,
        Disk,
    }

    #[derive(Copy, Clone)]
    struct EntryData {
        sizes: [i64; 3],
        sparse_size: u64,
    }

    struct ReadPlan {
        path: IoPath,
        length: i32,
        update_crc: bool,
        verify_crc: bool,
        previous_crc: u32,
    }

    struct WritePlan {
        path: IoPath,
        old_data: EntryData,
        new_size: i64,
        update_crc: bool,
        previous_crc: u32,
    }

    struct CloseChecksums {
        written: [bool; 3],
        valid: [bool; 3],
        crc: [u32; 3],
    }

    extern "Rust" {
        type EntryState;
        fn new_entry_state(optimistic: bool) -> Box<EntryState>;

        fn enqueue(self: &mut EntryState, operation: Operation);
        fn take_next(self: &mut EntryState, operation: &mut Operation) -> bool;
        fn queue_empty(self: &EntryState) -> bool;
        fn can_read_inline(self: &EntryState) -> bool;
        fn write_dispatch(self: &EntryState, stream: i32) -> WriteDispatch;

        fn state(self: &EntryState) -> State;
        fn reset(self: &mut EntryState);
        fn begin_ready_io(self: &mut EntryState) -> bool;
        fn enter_pending(self: &mut EntryState);
        fn finish_success(self: &mut EntryState);
        fn finish_failure(self: &mut EntryState);

        fn can_create_optimistically(self: &EntryState) -> bool;
        fn wait_for_prior_doom(self: &mut EntryState, open_or_create: bool);
        fn begin_creation(self: &mut EntryState, allow_existing: bool) -> CreationAction;
        fn note_creation(self: &mut EntryState, created: bool);
        fn record_prefetch(self: &mut EntryState, stream: i32, size: i64, crc: u32);

        fn add_client(self: &mut EntryState);
        fn release_client(self: &mut EntryState) -> bool;
        fn has_clients(self: &EntryState) -> bool;
        fn begin_close(self: &mut EntryState) -> CloseChecksums;

        fn is_doomed(self: &EntryState) -> bool;
        fn doom_completed(self: &EntryState) -> bool;
        fn mark_doom_queued(self: &mut EntryState);
        fn start_doom_waiter(self: &mut EntryState) -> bool;
        fn set_create_pending_doom(self: &mut EntryState);
        fn needs_deferred_doom_waiter(self: &EntryState) -> bool;
        fn prior_doom_complete(self: &mut EntryState);
        fn finish_doom(self: &mut EntryState, restore: State);

        fn data(self: &EntryState) -> EntryData;
        fn data_size(self: &EntryState, stream: i32) -> i64;
        fn update_data(self: &mut EntryState, data: EntryData);
        fn begin_read(
            self: &mut EntryState,
            stream: i32,
            offset: i64,
            length: i32,
            has_prefetch: bool,
        ) -> ReadPlan;
        fn begin_write(
            self: &mut EntryState,
            stream: i32,
            offset: i64,
            length: i32,
            truncate: bool,
        ) -> WritePlan;
        fn read_complete(
            self: &mut EntryState,
            stream: i32,
            offset: i64,
            result: i32,
            updated: bool,
            crc: u32,
        );
        fn write_complete(self: &mut EntryState, stream: i32, result: i32, updated: bool, crc: u32);
    }
}

use ffi::{
    CloseChecksums, CreationAction, EntryData, IoPath, Operation, ReadPlan, State, WriteDispatch,
    WritePlan,
};

const STREAM_COUNT: usize = 3;
// The initial zlib CRC32 for an empty stream.
const EMPTY_CRC32: u32 = 0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Doom {
    None,
    Queued,
    Completed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CreateAfterDoom {
    Normal,
    Waiting,
    WillDoomAgain,
}

#[derive(Clone, Copy, Default)]
struct Stream {
    // When nonzero, the CRC covers all bytes before this offset.
    crc_end: i32,
    crc: u32,
    written: bool,
}

struct EntryState {
    queue: VecDeque<Operation>,
    state: State,
    doom: Doom,
    create_after_doom: CreateAfterDoom,
    optimistic: bool,
    clients: i32,
    data: EntryData,
    streams: [Stream; STREAM_COUNT],
}

fn new_entry_state(optimistic: bool) -> Box<EntryState> {
    Box::new(EntryState {
        queue: VecDeque::new(),
        state: State::Uninitialized,
        doom: Doom::None,
        create_after_doom: CreateAfterDoom::Normal,
        optimistic,
        clients: 0,
        data: EntryData { sizes: [0; STREAM_COUNT], sparse_size: 0 },
        streams: [Stream::default(); STREAM_COUNT],
    })
}

impl EntryState {
    fn enqueue(&mut self, operation: Operation) {
        self.queue.push_back(operation);
    }

    fn take_next(&mut self, operation: &mut Operation) -> bool {
        if self.state == State::IoPending {
            return false;
        }
        let Some(next) = self.queue.pop_front() else {
            return false;
        };
        *operation = next;
        true
    }

    fn queue_empty(&self) -> bool {
        self.queue.is_empty()
    }

    fn can_read_inline(&self) -> bool {
        self.state == State::Ready && self.queue.is_empty()
    }

    fn write_dispatch(&self, stream: i32) -> WriteDispatch {
        if !self.can_read_inline() {
            return WriteDispatch::Queue;
        }
        if stream == 0 {
            return WriteDispatch::Inline;
        }
        if self.optimistic {
            return WriteDispatch::Optimistic;
        }
        WriteDispatch::Queue
    }

    fn state(&self) -> State {
        self.state
    }

    fn reset(&mut self) {
        self.state = if self.doom_completed() { State::Failure } else { State::Uninitialized };
        self.streams = [Stream::default(); STREAM_COUNT];
        // Only the dense streams are reset here. Sparse size is refreshed
        // from the worker on the next successful open or create.
        self.data.sizes = [0; STREAM_COUNT];
    }

    fn begin_ready_io(&mut self) -> bool {
        debug_assert!(self.state != State::IoPending);
        if self.state != State::Ready {
            return false;
        }
        self.enter_pending();
        true
    }

    fn enter_pending(&mut self) {
        debug_assert!(self.state != State::IoPending);
        self.state = State::IoPending;
    }

    fn finish_success(&mut self) {
        debug_assert!(self.state == State::IoPending);
        self.state = State::Ready;
    }

    fn finish_failure(&mut self) {
        debug_assert!(self.state == State::IoPending);
        self.state = State::Failure;
        self.doom = Doom::Completed;
    }

    fn can_create_optimistically(&self) -> bool {
        self.optimistic && self.state == State::Uninitialized && self.queue.is_empty()
    }

    fn wait_for_prior_doom(&mut self, open_or_create: bool) {
        if self.create_after_doom == CreateAfterDoom::Normal {
            return;
        }
        assert!(!open_or_create && self.create_after_doom == CreateAfterDoom::Waiting);
        self.enter_pending();
    }

    fn begin_creation(&mut self, allow_existing: bool) -> CreationAction {
        debug_assert!(self.state != State::IoPending);
        if self.state == State::Ready && allow_existing {
            return CreationAction::OpenExisting;
        }
        if self.state != State::Uninitialized {
            return CreationAction::Fail;
        }
        self.enter_pending();
        CreationAction::StartIo
    }

    fn note_creation(&mut self, created: bool) {
        if created {
            for stream in &mut self.streams {
                stream.written = true;
            }
        }
    }

    fn record_prefetch(&mut self, index: i32, size: i64, crc: u32) {
        let stream = &mut self.streams[index as usize];
        stream.crc = crc;
        stream.crc_end = size as i32;
    }

    fn add_client(&mut self) {
        self.clients += 1;
    }

    fn release_client(&mut self) -> bool {
        assert!(self.clients > 0);
        self.clients -= 1;
        self.clients == 0
    }

    fn has_clients(&self) -> bool {
        self.clients != 0
    }

    fn begin_close(&mut self) -> CloseChecksums {
        let mut checksums = CloseChecksums {
            written: [false; STREAM_COUNT],
            valid: [false; STREAM_COUNT],
            crc: [0; STREAM_COUNT],
        };
        if !self.begin_ready_io() {
            return checksums;
        }
        for (index, stream) in self.streams.iter().enumerate() {
            checksums.written[index] = stream.written;
            let size = self.data.sizes[index];
            if stream.written && size == i64::from(stream.crc_end) {
                checksums.valid[index] = true;
                checksums.crc[index] = if size == 0 { EMPTY_CRC32 } else { stream.crc };
            }
        }
        checksums
    }

    fn is_doomed(&self) -> bool {
        self.doom != Doom::None
    }

    fn doom_completed(&self) -> bool {
        self.doom == Doom::Completed
    }

    fn mark_doom_queued(&mut self) {
        debug_assert!(!self.is_doomed());
        self.doom = Doom::Queued;
    }

    fn start_doom_waiter(&mut self) -> bool {
        if self.create_after_doom == CreateAfterDoom::Normal {
            return true;
        }
        // The backend already tracks the earlier doom. Wait for it to free
        // that slot before registering this one.
        assert!(self.state == State::IoPending);
        assert!(self.create_after_doom == CreateAfterDoom::Waiting);
        self.create_after_doom = CreateAfterDoom::WillDoomAgain;
        false
    }

    fn set_create_pending_doom(&mut self) {
        assert!(self.create_after_doom == CreateAfterDoom::Normal);
        self.create_after_doom = CreateAfterDoom::Waiting;
    }

    fn needs_deferred_doom_waiter(&self) -> bool {
        assert!(self.state == State::IoPending);
        assert!(self.create_after_doom != CreateAfterDoom::Normal);
        self.create_after_doom == CreateAfterDoom::WillDoomAgain
    }

    fn prior_doom_complete(&mut self) {
        self.state = State::Uninitialized;
        self.create_after_doom = CreateAfterDoom::Normal;
    }

    fn finish_doom(&mut self, restore: State) {
        self.state = restore;
        self.doom = Doom::Completed;
    }

    fn data(&self) -> EntryData {
        self.data
    }

    fn data_size(&self, stream: i32) -> i64 {
        self.data.sizes[stream as usize]
    }

    fn update_data(&mut self, data: EntryData) {
        assert!(self.state == State::IoPending);
        self.data = data;
    }

    fn begin_read(&mut self, index: i32, offset: i64, length: i32, has_prefetch: bool) -> ReadPlan {
        let mut plan = ReadPlan {
            path: IoPath::Fail,
            length: 0,
            update_crc: false,
            verify_crc: false,
            previous_crc: EMPTY_CRC32,
        };
        debug_assert!(self.state != State::IoPending);
        if self.state != State::Ready {
            return plan;
        }

        let size = self.data_size(index);
        if offset >= size || length == 0 {
            plan.path = IoPath::Empty;
            return plan;
        }
        plan.length = i64::from(length).min(size - offset) as i32;
        self.enter_pending();
        if index == 0 || (index == 1 && has_prefetch) {
            assert!(size <= i64::from(i32::MAX));
            plan.path = IoPath::Memory;
            return plan;
        }

        let stream = self.streams[index as usize];
        plan.path = IoPath::Disk;
        if i64::from(stream.crc_end) == offset {
            plan.update_crc = true;
            // Overwriting part of a stream invalidates the stored checksum.
            plan.verify_crc = !stream.written;
            if offset != 0 {
                plan.previous_crc = stream.crc;
            }
        }
        plan
    }

    fn begin_write(&mut self, index: i32, offset: i64, length: i32, truncate: bool) -> WritePlan {
        let mut plan = WritePlan {
            path: IoPath::Fail,
            old_data: self.data,
            new_size: 0,
            update_crc: false,
            previous_crc: EMPTY_CRC32,
        };
        debug_assert!(self.state != State::IoPending);
        if self.state != State::Ready {
            return plan;
        }

        let old_size = self.data_size(index);
        let end = offset + i64::from(length);
        let new_size = if truncate { end } else { old_size.max(end) };
        if index != 0 && length == 0 && old_size == new_size {
            plan.path = IoPath::Empty;
            return plan;
        }

        self.enter_pending();
        self.data.sizes[index as usize] = new_size;
        plan.new_size = new_size;
        let stream = &mut self.streams[index as usize];
        stream.written = true;

        if index == 0 {
            assert!((0..=i64::from(i32::MAX)).contains(&old_size));
            // Close recomputes stream 0's checksum on the worker.
            stream.crc_end = 0;
            plan.path = IoPath::Memory;
            return plan;
        }

        // Rewriting already checksummed bytes invalidates the prefix.
        if offset < i64::from(stream.crc_end) {
            stream.crc_end = 0;
        }
        if offset == i64::from(stream.crc_end) {
            plan.update_crc = true;
            if offset != 0 {
                plan.previous_crc = stream.crc;
            }
        }

        if index == 1 {
            // Moving stream 0 in the shared file also requires rewriting its EOF record.
            self.streams[0].written = true;
        }
        plan.path = IoPath::Disk;
        plan
    }

    fn read_complete(&mut self, index: i32, offset: i64, result: i32, updated: bool, crc: u32) {
        if result > 0 && updated {
            debug_assert_eq!(i64::from(self.streams[index as usize].crc_end), offset);
        }
        self.write_complete(index, result, updated, crc);
    }

    fn write_complete(&mut self, index: i32, result: i32, updated: bool, crc: u32) {
        let stream = &mut self.streams[index as usize];
        if result < 0 {
            stream.crc_end = 0;
        } else if result > 0 && updated {
            // Keep the worker-facing prefix bookkeeping at its original width.
            stream.crc_end = stream.crc_end.wrapping_add(result);
            stream.crc = crc;
        }
    }
}
