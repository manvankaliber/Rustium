// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

mod websocket_inflater_state;

// State and scheduling for permessage-deflate. The inflater owns its buffers
// in Rust. Native code retains zlib, frames, predictors and transport.
#[cxx::bridge(namespace = "net::websocket_deflate")]
mod ffi {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum WriteMode {
        Idle,
        Compressed,
        Plain,
        Try,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ReadMode {
        Compressed,
        Plain,
        BadReservedBit,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum WriteOutput {
        Buffer,
        Emit,
        Decide,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ReadOutput {
        Continue,
        Finished,
        Yield,
    }

    extern "Rust" {
        type StreamState;
        fn new_stream_state(chunk_size: usize) -> Box<StreamState>;
        fn write_mode(self: &StreamState) -> WriteMode;
        fn prepare_write(self: &mut StreamState, opcode: i32);
        fn select_write(self: &mut StreamState, prediction: u8);
        fn write_opcode(self: &StreamState) -> i32;
        fn uncompressed_before_record(self: &mut StreamState, final_bit: bool);
        fn written_frame(self: &mut StreamState);
        fn write_output(self: &StreamState, final_bit: bool, output: usize) -> WriteOutput;
        fn complete_write(self: &mut StreamState);
        fn choose_original(original: u64, compressed: usize) -> bool;

        fn begin_read(self: &mut StreamState, opcode: i32, reserved1: bool) -> ReadMode;
        fn read_is_compressed(self: &StreamState) -> bool;
        fn read_opcode(self: &StreamState) -> i32;
        fn plain_read_complete(self: &mut StreamState, final_bit: bool);
        fn output_size(self: &StreamState, available: usize) -> usize;
        fn should_emit(self: &StreamState, available: usize, final_bit: bool) -> bool;
        fn emitted(
            self: &mut StreamState,
            final_bit: bool,
            remaining: usize,
            total: usize,
        ) -> ReadOutput;
        fn read_frame_complete(self: &mut StreamState, final_bit: bool);
        fn yield_after_frame(self: &StreamState, total: usize, pending: bool) -> bool;

        type DeflaterState;
        fn new_deflater_state(take_over: bool) -> Box<DeflaterState>;
        fn added(self: &mut DeflaterState);
        fn has_input(self: &DeflaterState) -> bool;
        fn finish(self: &mut DeflaterState) -> bool;
    }
}

use ffi::{ReadMode, ReadOutput, WriteMode, WriteOutput};

#[derive(Clone, Copy)]
enum Reading {
    Idle,
    Compressed,
    Plain,
}

pub struct StreamState {
    chunk_size: usize,
    reading: Reading,
    writing: WriteMode,
    read_opcode: i32,
    write_opcode: i32,
}

fn new_stream_state(chunk_size: usize) -> Box<StreamState> {
    assert!(chunk_size > 0);
    Box::new(StreamState {
        chunk_size,
        reading: Reading::Idle,
        writing: WriteMode::Idle,
        read_opcode: 1,
        write_opcode: 1,
    })
}

fn choose_original(original: u64, compressed: usize) -> bool {
    original <= compressed as u64
}

impl StreamState {
    fn write_mode(&self) -> WriteMode {
        match self.writing {
            WriteMode::Idle => WriteMode::Idle,
            WriteMode::Compressed => WriteMode::Compressed,
            WriteMode::Plain => WriteMode::Plain,
            WriteMode::Try => WriteMode::Try,
            _ => unreachable!(),
        }
    }

    fn prepare_write(&mut self, opcode: i32) {
        self.write_opcode = opcode;
    }

    fn select_write(&mut self, prediction: u8) {
        self.writing = match prediction {
            0 => WriteMode::Compressed,
            1 => WriteMode::Plain,
            2 => WriteMode::Try,
            _ => unreachable!("unknown predictor result"),
        };
    }

    fn write_opcode(&self) -> i32 {
        self.write_opcode
    }

    fn uncompressed_before_record(&mut self, final_bit: bool) {
        if final_bit {
            self.writing = WriteMode::Idle;
        }
    }

    fn written_frame(&mut self) {
        self.write_opcode = 0;
    }

    fn write_output(&self, final_bit: bool, output: usize) -> WriteOutput {
        match self.writing {
            WriteMode::Compressed if final_bit || output >= self.chunk_size => WriteOutput::Emit,
            WriteMode::Try if final_bit => WriteOutput::Decide,
            _ => WriteOutput::Buffer,
        }
    }

    fn complete_write(&mut self) {
        self.writing = WriteMode::Idle;
    }

    fn begin_read(&mut self, opcode: i32, reserved1: bool) -> ReadMode {
        match self.reading {
            Reading::Idle => {
                self.reading = if reserved1 { Reading::Compressed } else { Reading::Plain };
                self.read_opcode = opcode;
            }
            _ if reserved1 => return ReadMode::BadReservedBit,
            _ => {}
        }
        match self.reading {
            Reading::Compressed => ReadMode::Compressed,
            Reading::Plain => ReadMode::Plain,
            Reading::Idle => unreachable!(),
        }
    }

    fn read_is_compressed(&self) -> bool {
        matches!(self.reading, Reading::Compressed)
    }
    fn read_opcode(&self) -> i32 {
        self.read_opcode
    }

    fn plain_read_complete(&mut self, final_bit: bool) {
        if final_bit {
            self.reading = Reading::Idle;
        }
        self.read_opcode = 0;
    }

    fn output_size(&self, available: usize) -> usize {
        self.chunk_size.min(available)
    }

    fn should_emit(&self, available: usize, final_bit: bool) -> bool {
        available >= self.chunk_size || final_bit
    }

    fn emitted(&mut self, final_bit: bool, remaining: usize, total: usize) -> ReadOutput {
        self.read_opcode = 0;
        if final_bit && remaining == 0 {
            ReadOutput::Finished
        } else if total.wrapping_add(remaining) >= 2 * self.chunk_size {
            ReadOutput::Yield
        } else {
            ReadOutput::Continue
        }
    }

    fn read_frame_complete(&mut self, final_bit: bool) {
        if final_bit {
            self.reading = Reading::Idle;
        }
    }

    fn yield_after_frame(&self, total: usize, pending: bool) -> bool {
        total >= 2 * self.chunk_size && pending
    }
}

pub struct DeflaterState {
    take_over: bool,
    has_input: bool,
}

fn new_deflater_state(take_over: bool) -> Box<DeflaterState> {
    Box::new(DeflaterState { take_over, has_input: false })
}

impl DeflaterState {
    fn added(&mut self) {
        self.has_input = true;
    }
    fn has_input(&self) -> bool {
        self.has_input
    }
    // Every Finish path resets this marker, including zlib failures.
    fn finish(&mut self) -> bool {
        self.has_input = false;
        !self.take_over
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_selection_and_fragment_boundaries() {
        let mut s = new_stream_state(4);
        assert_eq!(s.write_mode(), WriteMode::Idle);
        s.prepare_write(1);
        s.select_write(0);
        assert_eq!(s.write_opcode(), 1);
        assert_eq!(s.write_output(false, 3), WriteOutput::Buffer);
        assert_eq!(s.write_output(false, 4), WriteOutput::Emit);
        s.written_frame();
        assert_eq!(s.write_opcode(), 0);
        assert_eq!(s.write_output(true, 0), WriteOutput::Emit);
        s.complete_write();
        s.prepare_write(2);
        s.select_write(2);
        assert_eq!(s.write_output(false, 100), WriteOutput::Buffer);
        assert_eq!(s.write_output(true, 0), WriteOutput::Decide);
        assert!(choose_original(3, 3));
        assert!(!choose_original(4, 3));
        s.complete_write();
        s.prepare_write(2);
        s.select_write(1);
        s.uncompressed_before_record(true);
        assert_eq!(s.write_mode(), WriteMode::Idle);
    }

    #[test]
    fn compressed_read_yield_and_resume() {
        let mut s = new_stream_state(4);
        assert_eq!(s.begin_read(1, true), ReadMode::Compressed);
        assert_eq!(s.read_opcode(), 1);
        assert!(s.should_emit(4, false));
        assert_eq!(s.output_size(7), 4);
        assert_eq!(s.emitted(false, 4, 4), ReadOutput::Yield);
        assert!(s.read_is_compressed());
        assert_eq!(s.read_opcode(), 0);
        assert_eq!(s.emitted(true, 0, 4), ReadOutput::Finished);
        s.read_frame_complete(true);
        assert_eq!(s.begin_read(2, false), ReadMode::Plain);
        s.plain_read_complete(false);
        assert_eq!(s.begin_read(0, true), ReadMode::BadReservedBit);
        assert_eq!(s.begin_read(0, false), ReadMode::Plain);
        s.plain_read_complete(true);
        assert_eq!(s.begin_read(1, true), ReadMode::Compressed);
        assert!(s.should_emit(0, true));
    }

    #[test]
    fn read_yield_boundaries_and_new_messages() {
        let mut s = new_stream_state(4);
        assert_eq!(s.begin_read(2, false), ReadMode::Plain);
        s.plain_read_complete(false);
        assert_eq!(s.read_opcode(), 0);
        assert_eq!(s.begin_read(0, false), ReadMode::Plain);
        s.plain_read_complete(true);
        assert_eq!(s.begin_read(1, true), ReadMode::Compressed);
        assert_eq!(s.read_opcode(), 1);
        assert_eq!(s.emitted(false, 3, 4), ReadOutput::Continue);
        assert_eq!(s.emitted(false, 4, 4), ReadOutput::Yield);
        assert!(!s.yield_after_frame(7, true));
        assert!(!s.yield_after_frame(8, false));
        assert!(s.yield_after_frame(8, true));
        assert_eq!(s.emitted(true, 0, 8), ReadOutput::Finished);
        s.read_frame_complete(true);
        assert_eq!(s.begin_read(2, true), ReadMode::Compressed);
        assert_eq!(s.read_opcode(), 2);
    }

    #[test]
    fn takeover_and_empty_finish() {
        for (take_over, reset) in [(true, false), (false, true)] {
            let mut s = new_deflater_state(take_over);
            assert!(!s.has_input());
            assert_eq!(s.finish(), reset);
            s.added();
            assert!(s.has_input());
            assert_eq!(s.finish(), reset);
            assert!(!s.has_input());
        }
    }
}
