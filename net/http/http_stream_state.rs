// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Owns the HTTP/1 operation state and upload-error arbitration. Native code
// owns buffers, sockets, callbacks, feature observations, and NetLog. No Rust
// borrow crosses a native call or callback.
#[cxx::bridge(namespace = "net::http_stream_state")]
mod ffi {
    enum HeaderPhase {
        Body,
        Informational,
        EmptyFinal,
    }
    enum BodyStep {
        Write,
        ReadUpload,
        Finish,
    }
    enum HeaderWriteStep {
        Continue,
        SendBody,
        Finish,
    }
    struct HeaderCompletion {
        result: i32,
        hide_headers: bool,
        clear_response: bool,
    }
    extern "Rust" {
        type UploadBuffer;
        fn new_upload_buffer() -> Box<UploadBuffer>;
        fn written(self: &UploadBuffer) -> i32;
        fn consumed(self: &UploadBuffer) -> i32;
        fn remaining(self: &UploadBuffer) -> i32;
        fn set_offset(self: &mut UploadBuffer, offset: i32);
        fn append(self: &mut UploadBuffer, count: i32);
        fn clear(self: &mut UploadBuffer);
        type Machine;
        fn new_machine() -> Box<Machine>;
        fn state(self: &Machine) -> u8;
        fn set_state(self: &mut Machine, state: u8);
        fn take_state(self: &mut Machine) -> u8;
        fn begin_headers(self: &mut Machine, buffered: bool) -> bool;
        fn begin_body(self: &mut Machine) -> bool;
        fn after_header_write(
            self: &mut Machine,
            remaining: bool,
            has_upload: bool,
            chunked: bool,
            nonempty_body: bool,
            body_eof: bool,
        ) -> HeaderWriteStep;
        fn send_body_step(self: &mut Machine, has_buffered: bool, chunked: bool) -> BodyStep;
        fn upload_write_error(self: &mut Machine, result: i32, can_retry: bool) -> i32;
        fn mark_last_chunk(self: &mut Machine);
        fn after_upload_read(self: &mut Machine, result: i32);
        fn upload_error(self: &Machine) -> i32;
        fn complete_headers(
            self: &mut Machine,
            result: i32,
            has_headers: bool,
            status_class: i32,
        ) -> HeaderCompletion;
        fn header_pending(self: &mut Machine, buffered: usize, maximum: usize) -> bool;
        fn header_phase(self: &Machine, body_length: i64, status: i32) -> HeaderPhase;
        fn body_length(self: &Machine) -> i64;
        fn set_body_length(self: &mut Machine, length: i64);
        fn body_read(self: &Machine) -> i64;
        fn add_body_read(self: &mut Machine, amount: i32);
        fn saw_status_line(self: &Machine) -> bool;
        fn mark_status_line(self: &mut Machine);
        fn mark_discarded(self: &mut Machine);
        fn discarded(self: &Machine) -> bool;
        fn reused_for_response_detection(reuse_type: i32) -> bool;
        fn reused_for_load_timing(reuse_type: i32) -> bool;
        fn should_merge(
            has_body: bool,
            in_memory: bool,
            body_size: u64,
            header_size: u64,
            max_size: u64,
        ) -> bool;
    }
}
use ffi::{BodyStep, HeaderCompletion, HeaderPhase, HeaderWriteStep};

// Values are tied to the native State enum by static_asserts at the bridge.
const NONE: u8 = 0;
const SEND_HEADERS: u8 = 1;
const SEND_HEADERS_COMPLETE: u8 = 2;
const SEND_BODY: u8 = 3;
const SEND_BODY_COMPLETE: u8 = 4;
const SEND_REQUEST_READ_BODY_COMPLETE: u8 = 5;
const SEND_REQUEST_COMPLETE: u8 = 6;
const READ_HEADERS: u8 = 7;
const READ_HEADERS_COMPLETE: u8 = 8;
const READ_BODY: u8 = 9;
const READ_BODY_COMPLETE: u8 = 10;
const DONE: u8 = 11;

// The native SeekableIOBuffer retains allocation and CHECKs. The Rust object
// only tracks the logical written/consumed cursors; no pointers cross here.
pub struct UploadBuffer {
    written: i32,
    consumed: i32,
}
fn new_upload_buffer() -> Box<UploadBuffer> {
    Box::new(UploadBuffer { written: 0, consumed: 0 })
}
impl UploadBuffer {
    fn written(&self) -> i32 {
        self.written
    }
    fn consumed(&self) -> i32 {
        self.consumed
    }
    fn remaining(&self) -> i32 {
        self.written.wrapping_sub(self.consumed)
    }
    fn set_offset(&mut self, offset: i32) {
        self.consumed = offset;
    }
    fn append(&mut self, count: i32) {
        self.written = self.written.wrapping_add(count);
    }
    fn clear(&mut self) {
        self.written = 0;
        self.consumed = 0;
    }
}

pub struct Machine {
    state: u8,
    body_length: i64,
    body_read: i64,
    upload_error: i32,
    sent_last_chunk: bool,
    discarded: bool,
    saw_status_line: bool,
}
fn new_machine() -> Box<Machine> {
    Box::new(Machine {
        state: NONE,
        body_length: -1,
        body_read: 0,
        upload_error: 0,
        sent_last_chunk: false,
        discarded: false,
        saw_status_line: false,
    })
}
impl Machine {
    fn state(&self) -> u8 {
        self.state
    }
    fn set_state(&mut self, state: u8) {
        assert!(matches!(state, NONE | SEND_HEADERS | SEND_HEADERS_COMPLETE | SEND_BODY |
            SEND_BODY_COMPLETE | SEND_REQUEST_READ_BODY_COMPLETE | SEND_REQUEST_COMPLETE |
            READ_HEADERS | READ_HEADERS_COMPLETE | READ_BODY | READ_BODY_COMPLETE | DONE));
        self.state = state;
    }
    fn take_state(&mut self) -> u8 {
        std::mem::replace(&mut self.state, NONE)
    }
    // Caller checks STATE_NONE/STATE_DONE and owns any buffered byte count.
    fn begin_headers(&mut self, buffered: bool) -> bool {
        if self.state == DONE {
            return false;
        }
        self.state = if buffered { READ_HEADERS_COMPLETE } else { READ_HEADERS };
        true
    }
    fn begin_body(&mut self) -> bool {
        if self.state == DONE {
            return false;
        }
        self.state = READ_BODY;
        true
    }
    fn after_header_write(
        &mut self,
        remaining: bool,
        has_upload: bool,
        chunked: bool,
        nonempty_body: bool,
        body_eof: bool,
    ) -> HeaderWriteStep {
        if remaining {
            self.state = SEND_HEADERS;
            HeaderWriteStep::Continue
        } else if has_upload && (chunked || (nonempty_body && !body_eof)) {
            // Native logging happens before the SEND_BODY transition.
            HeaderWriteStep::SendBody
        } else {
            self.state = SEND_REQUEST_COMPLETE;
            HeaderWriteStep::Finish
        }
    }
    fn send_body_step(&mut self, has_buffered: bool, chunked: bool) -> BodyStep {
        if has_buffered {
            self.state = SEND_BODY_COMPLETE;
            BodyStep::Write
        } else if chunked && self.sent_last_chunk {
            self.state = SEND_REQUEST_COMPLETE;
            BodyStep::Finish
        } else {
            // Native clears its upload buffer before publishing this state.
            BodyStep::ReadUpload
        }
    }
    // `can_retry` incorporates the ERR_CONNECTION_RESET check and, for merged
    // headers/body, whether all request header bytes were already consumed.
    fn upload_write_error(&mut self, result: i32, can_retry: bool) -> i32 {
        self.state = SEND_REQUEST_COMPLETE;
        if can_retry {
            self.upload_error = result;
            0
        } else {
            result
        }
    }
    fn mark_last_chunk(&mut self) {
        self.sent_last_chunk = true;
    }
    fn after_upload_read(&mut self, result: i32) {
        if result <= 0 {
            self.state = SEND_REQUEST_COMPLETE;
        } else {
            self.state = SEND_BODY;
        }
    }
    fn upload_error(&self) -> i32 {
        self.upload_error
    }
    fn complete_headers(
        &mut self,
        mut result: i32,
        has_headers: bool,
        status_class: i32,
    ) -> HeaderCompletion {
        let mut hide_headers = false;
        if self.upload_error != 0 && (result < 0 || !matches!(status_class, 1 | 4 | 5)) {
            self.state = DONE;
            result = self.upload_error;
            hide_headers = true;
        }
        let clear_response = self.state == DONE || !has_headers || status_class != 1;
        HeaderCompletion { result, hide_headers, clear_response }
    }
    fn header_pending(&mut self, buffered: usize, maximum: usize) -> bool {
        if buffered >= maximum {
            self.state = DONE;
            true
        } else {
            self.state = READ_HEADERS;
            false
        }
    }
    fn header_phase(&self, body_length: i64, status: i32) -> HeaderPhase {
        if body_length != 0 {
            HeaderPhase::Body
        } else if status / 100 == 1 {
            HeaderPhase::Informational
        } else {
            HeaderPhase::EmptyFinal
        }
    }
    fn body_length(&self) -> i64 {
        self.body_length
    }
    fn set_body_length(&mut self, length: i64) {
        self.body_length = length;
    }
    fn body_read(&self) -> i64 {
        self.body_read
    }
    fn add_body_read(&mut self, amount: i32) {
        self.body_read = self.body_read.wrapping_add(i64::from(amount));
    }
    fn saw_status_line(&self) -> bool {
        self.saw_status_line
    }
    fn mark_status_line(&mut self) {
        self.saw_status_line = true;
    }
    fn mark_discarded(&mut self) {
        self.discarded = true;
    }
    fn discarded(&self) -> bool {
        self.discarded
    }
}
// A connected but previously unused idle socket counts as reused for load
// timing, but must not be treated as a previously used socket for HTTP/0.9
// empty-response detection.
fn reused_for_response_detection(reuse_type: i32) -> bool {
    reuse_type == 2
}
fn reused_for_load_timing(reuse_type: i32) -> bool {
    matches!(reuse_type, 1 | 2)
}

fn should_merge(
    has_body: bool,
    in_memory: bool,
    body_size: u64,
    header_size: u64,
    max_size: u64,
) -> bool {
    has_body && in_memory && body_size > 0 && header_size.wrapping_add(body_size) <= max_size
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lifecycle_and_prebuffered_headers() {
        let mut m = new_machine();
        assert!(m.begin_headers(false));
        assert_eq!(m.take_state(), READ_HEADERS);
        assert_eq!(m.state(), NONE);
        assert!(m.begin_headers(true));
        assert_eq!(m.state(), READ_HEADERS_COMPLETE);
        m.set_state(DONE);
        assert!(!m.begin_headers(true));
        assert!(!m.begin_body());
        assert_eq!(m.state(), DONE);
    }
    #[test]
    fn request_writes_and_chunked_upload() {
        let mut m = new_machine();
        assert!(matches!(m.after_header_write(true, true, true, false, false), HeaderWriteStep::Continue));
        assert_eq!(m.take_state(), SEND_HEADERS);
        assert!(matches!(m.after_header_write(false, true, true, false, true), HeaderWriteStep::SendBody));
        m.set_state(SEND_BODY);
        assert!(matches!(m.send_body_step(false, true), BodyStep::ReadUpload));
        m.set_state(SEND_REQUEST_READ_BODY_COMPLETE);
        m.mark_last_chunk();
        m.after_upload_read(5);
        assert_eq!(m.state(), SEND_BODY);
        assert!(matches!(m.send_body_step(true, true), BodyStep::Write));
        assert!(matches!(m.send_body_step(false, true), BodyStep::Finish));
        assert_eq!(m.state(), SEND_REQUEST_COMPLETE);
        let mut n = new_machine();
        assert!(matches!(n.after_header_write(false, true, false, true, true), HeaderWriteStep::Finish));
        n.after_upload_read(-9);
        assert_eq!(n.state(), SEND_REQUEST_COMPLETE);
    }
    #[test]
    fn upload_failure_arbitration_and_informational_responses() {
        for (result, has, class, expected, hide, clear) in [
            (-2, false, 0, -101, true, true),
            (0, true, 1, 0, false, false),
            (0, true, 4, 0, false, true),
            (0, true, 5, 0, false, true),
            (0, true, 2, -101, true, true),
            (0, true, 3, -101, true, true),
        ] {
            let mut m = new_machine();
            assert_eq!(m.upload_write_error(-101, true), 0);
            let x = m.complete_headers(result, has, class);
            assert_eq!((x.result, x.hide_headers, x.clear_response), (expected, hide, clear));
        }
        let mut m = new_machine();
        assert_eq!(m.upload_write_error(-7, false), -7);
        assert_eq!(m.upload_error(), 0);
        m.mark_discarded();
        assert!(m.discarded());
    }
    #[test]
    fn merge_boundary_and_unsigned_wrap() {
        assert!(!should_merge(false, true, 1, 0, 1400));
        assert!(!should_merge(true, true, 0, 10, 1400));
        assert!(should_merge(true, true, 400, 1000, 1400));
        assert!(!should_merge(true, true, 401, 1000, 1400));
        assert!(should_merge(true, true, u64::MAX, 1, 1400));
    }
    #[test]
    fn header_limits_informational_and_final() {
        let mut m = new_machine();
        assert!(!m.header_pending(4095, 4096));
        assert_eq!(m.state(), READ_HEADERS);
        assert!(m.header_pending(4096, 4096));
        assert_eq!(m.state(), DONE);
        m.set_state(NONE);
        assert!(matches!(m.header_phase(0, 103), HeaderPhase::Informational));
        assert_eq!(m.state(), NONE);
        assert!(matches!(m.header_phase(-1, 200), HeaderPhase::Body));
        assert!(matches!(m.header_phase(0, 204), HeaderPhase::EmptyFinal));
        m.set_state(DONE);
        assert_eq!(m.state(), DONE);
        assert!(!m.saw_status_line());
        m.mark_status_line();
        assert!(m.saw_status_line());
    }

    #[test]
    fn upload_buffer_partial_writes_and_clear() {
        let mut b = new_upload_buffer();
        b.append(8);
        b.set_offset(3);
        assert_eq!((b.written(), b.consumed(), b.remaining()), (8, 3, 5));
        b.set_offset(8);
        assert_eq!(b.remaining(), 0);
        b.clear();
        assert_eq!((b.written(), b.consumed(), b.remaining()), (0, 0, 0));
        b.append(4);
        assert_eq!(b.remaining(), 4);
    }
    #[test]
    fn socket_reuse_distinguishes_unused_idle() {
        assert!(!reused_for_response_detection(0));
        assert!(!reused_for_load_timing(0));
        assert!(!reused_for_response_detection(1));
        assert!(reused_for_load_timing(1));
        assert!(reused_for_response_detection(2));
        assert!(reused_for_load_timing(2));
        assert!(!reused_for_response_detection(3));
        assert!(!reused_for_load_timing(3));
    }
    #[test]
    fn body_count_and_length_persist_across_interim_headers() {
        let mut m = new_machine();
        assert_eq!((m.body_length(), m.body_read()), (-1, 0));
        m.set_body_length(3);
        m.add_body_read(2);
        assert_eq!((m.body_length(), m.body_read()), (3, 2));
        m.add_body_read(1);
        assert_eq!(m.body_read(), 3);
    }
}
