// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::BTreeMap;

#[cxx::bridge(namespace = "net::http_cache_writers")]
mod ffi {
    enum Action {
        Pending,
        ValidatePartialRead,
        WritePartial,
        WriteBody,
        InspectEof,
        Finalize,
        WriteMetadata,
        Done,
    }

    enum EffectKind {
        NotifyWaiter,
        EraseWriter,
        LogWriteFailure,
        LogFinalizeLimit,
        DiscardEntry,
        TruncateEntry,
        ResetCompressor,
        ReleaseMetadata,
        StoreEncodedSize,
        DoomEntry,
        FailEntry,
        PromoteReaders,
    }

    struct Effect {
        kind: EffectKind,
        writer: usize,
        result: i32,
    }

    struct Step {
        action: Action,
        writer: usize,
        timed_writer: usize,
        result: i32,
        try_compression: bool,
        use_wire_size: bool,
        effects: Vec<Effect>,
    }

    // The output length and flush count describe the operation just started,
    // so they are available even if its disk result is pending.
    struct IoResult {
        result: i32,
        compressing: bool,
        output_len: i32,
        finalize_remaining: i32,
    }

    struct JoinStatus {
        allowed: bool,
        pattern: i32,
    }

    struct Removal {
        empty: bool,
        reset_network: bool,
    }

    enum StopAction {
        Reject,
        Keep,
        Doom,
    }

    enum Truncation {
        Skip,
        Discard,
        Inspect,
        Mark,
    }

    extern "Rust" {
        type WritersState;
        fn new_writers_state(
            initial_pattern: i32,
            pending: i32,
            cache_write_failure: i32,
            cache_race: i32,
        ) -> Box<WritersState>;
        fn add_writer(
            self: &mut WritersState,
            writer: usize,
            pattern: i32,
            shared: bool,
            partial: bool,
            truncated: bool,
            has_headers: bool,
            full_response_valid: bool,
        ) -> bool;
        fn remove_writer(self: &mut WritersState, writer: usize) -> Removal;
        fn clear_writers_for_promotion(self: &mut WritersState);
        fn count(self: &WritersState) -> usize;
        fn has_writer(self: &WritersState, writer: usize) -> bool;
        fn join_status(self: &WritersState) -> JoinStatus;
        fn can_join(self: &WritersState, compressor_is_empty: bool) -> bool;
        fn exclusive(self: &WritersState) -> bool;
        fn network_read_only(self: &WritersState) -> bool;
        fn compressing(self: &WritersState) -> bool;
        fn stop_caching(
            self: &mut WritersState,
            keep_entry: bool,
            compressor_has_input: bool,
        ) -> StopAction;
        fn stop_compression(self: &mut WritersState);
        fn can_check_truncation(self: &WritersState, keep_entry: bool) -> Truncation;
        fn check_truncation(content_length: u64, current_size: i32, encoded: bool) -> Truncation;
        fn begin_read(self: &mut WritersState, writer: usize, len: i32) -> bool;
        fn advance(self: &mut WritersState, io: IoResult) -> Step;
        fn inspect_eof(self: &mut WritersState, content_length: i64, received: i64) -> Step;
    }
}

use ffi::{
    Action, Effect, EffectKind, IoResult, JoinStatus, Removal, Step, StopAction, Truncation,
};

const MAX_FINALIZE_ROUNDS: u32 = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Reading,
    ValidatingPartial,
    StartingBodyWrite,
    WritingBody,
    CheckingEof,
    StartingFinalize,
    WritingFinalize,
    StartingMetadata,
    WritingMetadata,
}

pub struct WritersState {
    phase: Phase,
    // Identifiers preserve the traversal order of the native transaction maps.
    // C++ retains the transaction pointers, buffers and callbacks.
    writers: BTreeMap<usize, bool>,
    waiters: BTreeMap<usize, i32>,
    active: usize,
    exclusive: bool,
    pattern: i32,
    partial_do_not_truncate: bool,
    network_read_only: bool,
    compressing: bool,
    write_len: i32,
    output_len: i32,
    finalize_remaining: i32,
    finalize_rounds: u32,
    pending: i32,
    cache_write_failure: i32,
    cache_race: i32,
}

fn new_writers_state(
    initial_pattern: i32,
    pending: i32,
    cache_write_failure: i32,
    cache_race: i32,
) -> Box<WritersState> {
    Box::new(WritersState {
        phase: Phase::Idle,
        writers: BTreeMap::new(),
        waiters: BTreeMap::new(),
        active: 0,
        exclusive: false,
        pattern: initial_pattern,
        partial_do_not_truncate: false,
        network_read_only: false,
        compressing: false,
        write_len: 0,
        output_len: 0,
        finalize_remaining: 0,
        finalize_rounds: 0,
        pending,
        cache_write_failure,
        cache_race,
    })
}

impl Step {
    fn new(action: Action, result: i32) -> Self {
        Self {
            action,
            writer: 0,
            timed_writer: 0,
            result,
            try_compression: false,
            use_wire_size: false,
            effects: Vec::new(),
        }
    }

    fn effect(&mut self, kind: EffectKind) {
        self.add_effect(kind, 0, 0);
    }

    fn add_effect(&mut self, kind: EffectKind, writer: usize, result: i32) {
        self.effects.push(Effect { kind, writer, result });
    }
}

fn check_truncation(content_length: u64, current_size: i32, encoded: bool) -> Truncation {
    if content_length == 0 || current_size == 0 || encoded {
        Truncation::Discard
    } else if current_size < 0 || content_length <= current_size as u64 {
        Truncation::Skip
    } else {
        Truncation::Mark
    }
}

impl WritersState {
    fn add_writer(
        &mut self,
        writer: usize,
        pattern: i32,
        shared: bool,
        partial: bool,
        truncated: bool,
        has_headers: bool,
        full_response_valid: bool,
    ) -> bool {
        debug_assert!(self.join_status().allowed);
        if self.writers.is_empty() {
            self.pattern = pattern;
            self.exclusive = !shared;
        }
        if partial && !truncated {
            debug_assert!(!self.partial_do_not_truncate);
            self.partial_do_not_truncate = true;
        }
        let previous = self.writers.insert(writer, partial);
        debug_assert!(previous.is_none());
        has_headers && (partial || full_response_valid)
    }

    fn remove_writer(&mut self, writer: usize) -> Removal {
        let previous = self.writers.remove(&writer);
        debug_assert!(previous.is_some());
        if self.active == writer {
            self.active = 0;
        } else {
            self.waiters.remove(&writer);
        }
        let empty = self.writers.is_empty();
        Removal { empty, reset_network: empty && self.phase == Phase::Idle }
    }

    fn clear_writers_for_promotion(&mut self) {
        debug_assert!(self.active == 0 && self.waiters.is_empty());
        self.writers.clear();
    }

    fn count(&self) -> usize {
        self.writers.len()
    }

    fn has_writer(&self, writer: usize) -> bool {
        self.writers.contains_key(&writer)
    }

    fn join_status(&self) -> JoinStatus {
        JoinStatus {
            allowed: self.writers.is_empty() || (!self.exclusive && !self.network_read_only),
            pattern: self.pattern,
        }
    }

    fn can_join(&self, compressor_is_empty: bool) -> bool {
        // The compressor has already been released during the metadata write.
        !self.compressing || compressor_is_empty
    }

    fn exclusive(&self) -> bool {
        self.exclusive
    }

    fn network_read_only(&self) -> bool {
        self.network_read_only
    }

    fn compressing(&self) -> bool {
        self.compressing
    }

    fn stop_caching(&mut self, keep_entry: bool, compressor_has_input: bool) -> StopAction {
        if self.writers.len() != 1 {
            return StopAction::Reject;
        }
        self.network_read_only = true;
        if keep_entry && !(self.compressing && compressor_has_input) {
            StopAction::Keep
        } else {
            StopAction::Doom
        }
    }

    fn stop_compression(&mut self) {
        self.compressing = false;
    }

    fn can_check_truncation(&self, keep_entry: bool) -> Truncation {
        if self.compressing {
            // A partial zstd frame cannot be decoded.
            Truncation::Discard
        } else if !keep_entry || self.partial_do_not_truncate {
            Truncation::Skip
        } else {
            Truncation::Inspect
        }
    }

    // True means that the native buffer and callback belong in the wait queue.
    fn begin_read(&mut self, writer: usize, len: i32) -> bool {
        if self.phase != Phase::Idle {
            self.waiters.entry(writer).or_insert(len);
            return true;
        }
        debug_assert!(self.active == 0 && self.has_writer(writer));
        self.phase = Phase::Reading;
        self.active = writer;
        false
    }

    fn active_is_partial(&self) -> bool {
        self.writers.get(&self.active).copied().unwrap_or(false)
    }

    fn advance(&mut self, io: IoResult) -> Step {
        match self.phase {
            Phase::StartingBodyWrite => {
                self.compressing = io.compressing;
                self.output_len = io.output_len;
                self.phase = Phase::WritingBody;
            }
            Phase::StartingFinalize => {
                self.output_len = io.output_len;
                self.finalize_remaining = io.finalize_remaining;
                self.phase = Phase::WritingFinalize;
            }
            Phase::StartingMetadata => {
                self.output_len = io.output_len;
                self.phase = Phase::WritingMetadata;
            }
            _ => {}
        }

        let result = io.result;
        if result == self.pending {
            return Step::new(Action::Pending, result);
        }
        match self.phase {
            Phase::Reading if result > 0 && self.active_is_partial() => {
                self.phase = Phase::ValidatingPartial;
                let mut step = Step::new(Action::ValidatePartialRead, result);
                step.writer = self.active;
                step
            }
            Phase::Reading | Phase::ValidatingPartial => self.network_read(result),
            Phase::WritingBody => self.body_written(result),
            Phase::WritingFinalize => self.finalize_written(result),
            Phase::WritingMetadata => self.metadata_written(result),
            _ => unreachable!("writer completion without an outstanding operation"),
        }
    }

    fn network_read(&mut self, result: i32) -> Step {
        if result < 0 {
            return self.network_failure(result);
        }
        self.write_len = result;
        if result == 0 || self.network_read_only {
            self.output_len = 0;
            return self.body_written(result);
        }

        self.phase = Phase::StartingBodyWrite;
        let action =
            if self.active_is_partial() { Action::WritePartial } else { Action::WriteBody };
        let mut step = Step::new(action, result);
        step.writer = self.active;
        step.try_compression = !self.compressing && self.writers.len() == 1;
        step
    }

    fn body_written(&mut self, result: i32) -> Step {
        let expected = if self.compressing { self.output_len } else { self.write_len };
        if result != expected {
            return self.cache_write_failed();
        }
        if self.active_is_partial() {
            // Range transactions decide whether to return to the headers phase.
            return self.done(self.write_len);
        }
        let mut step = if self.write_len == 0 {
            self.phase = Phase::CheckingEof;
            let mut step = Step::new(Action::InspectEof, 0);
            step.use_wire_size = self.compressing;
            step
        } else {
            let mut step = Step::new(Action::Done, self.write_len);
            self.notify_waiters(&mut step, self.write_len);
            step
        };
        step.timed_writer = self.active;
        if step.action == Action::Done {
            self.set_idle();
        }
        step
    }

    fn inspect_eof(&mut self, content_length: i64, received: i64) -> Step {
        debug_assert!(self.phase == Phase::CheckingEof);
        if content_length >= 0 && content_length > received {
            return self.network_failure(0);
        }
        if self.compressing {
            self.phase = Phase::StartingFinalize;
            return Step::new(Action::Finalize, 0);
        }
        let mut step = Step::new(Action::Done, self.write_len);
        step.effect(EffectKind::StoreEncodedSize);
        self.complete_writing(&mut step);
        step
    }

    fn finalize_written(&mut self, result: i32) -> Step {
        if result != self.output_len || !self.compressing {
            let mut step = Step::new(Action::Done, self.write_len);
            step.effect(EffectKind::ResetCompressor);
            self.compressed_failure(&mut step);
            return step;
        }
        if self.finalize_remaining > 0 {
            self.finalize_rounds += 1;
            if self.finalize_rounds <= MAX_FINALIZE_ROUNDS {
                self.phase = Phase::StartingFinalize;
                return Step::new(Action::Finalize, 0);
            }
            let mut step = Step::new(Action::Done, self.write_len);
            step.effect(EffectKind::LogFinalizeLimit);
            step.effect(EffectKind::ResetCompressor);
            self.compressed_failure(&mut step);
            return step;
        }
        self.phase = Phase::StartingMetadata;
        Step::new(Action::WriteMetadata, 0)
    }

    fn metadata_written(&mut self, result: i32) -> Step {
        let mut step = Step::new(Action::Done, self.write_len);
        step.effect(EffectKind::ReleaseMetadata);
        if result == self.output_len {
            self.complete_writing(&mut step);
        } else {
            self.compressed_failure(&mut step);
        }
        step
    }

    fn network_failure(&mut self, result: i32) -> Step {
        let mut step = Step::new(Action::Done, result);
        self.remove_followers(&mut step, result, result);
        self.erase_active(&mut step, result);
        step.effect(EffectKind::TruncateEntry);
        step.effect(EffectKind::FailEntry);
        self.set_idle();
        step
    }

    fn cache_write_failed(&mut self) -> Step {
        let mut step = Step::new(Action::Done, self.write_len);
        step.effect(EffectKind::LogWriteFailure);
        self.remove_followers(&mut step, self.cache_write_failure, self.cache_write_failure);
        self.network_read_only = true;
        self.stop_compression();
        step.effect(EffectKind::ResetCompressor);
        step.effect(EffectKind::DiscardEntry);
        if self.active == 0 {
            step.effect(EffectKind::FailEntry);
        } else {
            step.effect(EffectKind::DoomEntry);
        }
        self.set_idle();
        step
    }

    fn compressed_failure(&mut self, step: &mut Step) {
        step.effect(EffectKind::DiscardEntry);
        self.notify_waiters(step, self.write_len);
        self.erase_active(step, 0);
        step.effect(EffectKind::FailEntry);
        self.set_idle();
    }

    fn complete_writing(&mut self, step: &mut Step) {
        self.erase_active(step, 0);
        if self.compressing {
            // Idle writers must reload the metadata before reading the frame.
            self.remove_followers(step, self.write_len, self.cache_race);
            step.effect(EffectKind::FailEntry);
        } else {
            self.notify_waiters(step, self.write_len);
            step.effect(EffectKind::PromoteReaders);
        }
        self.set_idle();
    }

    fn plan_waiters(&self, step: &mut Step, result: i32) {
        for (&writer, &len) in &self.waiters {
            let callback_result = if result >= 0 { len.min(result) } else { result };
            step.add_effect(EffectKind::NotifyWaiter, writer, callback_result);
            if result <= 0 {
                step.add_effect(EffectKind::EraseWriter, writer, result);
            }
        }
    }

    fn notify_waiters(&mut self, step: &mut Step, result: i32) {
        self.plan_waiters(step, result);
        self.waiters.clear();
    }

    fn remove_followers(&mut self, step: &mut Step, waiter_result: i32, idle_result: i32) {
        self.plan_waiters(step, waiter_result);
        for &writer in self.writers.keys() {
            if writer != self.active && !self.waiters.contains_key(&writer) {
                step.add_effect(EffectKind::EraseWriter, writer, idle_result);
            }
        }
        self.waiters.clear();
    }

    fn erase_active(&self, step: &mut Step, result: i32) {
        if self.active != 0 {
            step.add_effect(EffectKind::EraseWriter, self.active, result);
        }
    }

    fn set_idle(&mut self) {
        self.phase = Phase::Idle;
        self.active = 0;
    }

    fn done(&mut self, result: i32) -> Step {
        self.set_idle();
        Step::new(Action::Done, result)
    }
}
