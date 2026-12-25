// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::websocket_compression")]
mod ffi {
    #[derive(Clone, Copy, Default)]
    struct Header {
        payload_length: u64,
        opcode: i32,
        final_bit: bool,
        reserved1: bool,
    }

    enum Prediction {
        Deflate = 0,
        Original = 1,
        Trial = 2,
        Unknown = 3,
    }

    enum InputAction {
        Pass,
        Predict,
        Original,
        Feed,
        Finish,
        ProtocolError,
    }

    enum WriteAction {
        Drop,
        Hold,
        Emit,
        EmitOriginals,
    }

    struct WriteStep {
        action: WriteAction,
        header: Header,
        first_frame: usize,
    }

    enum ReadAction {
        Advance,
        Drain,
        Suspend,
        Return,
    }

    struct ReadStep {
        action: ReadAction,
        header: Header,
        drain_size: usize,
    }

    enum Message {
        Idle,
        Plain,
        Compressed,
        Trial,
    }

    // Kept inline in the stream. C++ only passes it back to these steps.
    struct CompressionState {
        chunk_size: usize,
        read_mode: Message,
        read_opcode: i32,
        write_mode: Message,
        write_opcode: i32,
        trial_first_frame: usize,
        trial_length: u64,
    }

    extern "Rust" {
        fn new_compression_state(chunk_size: usize) -> CompressionState;
        fn write_input(
            state: &mut CompressionState,
            frame: Header,
            index: usize,
            last_in_batch: bool,
            prediction: Prediction,
        ) -> InputAction;
        fn write_output(
            state: &mut CompressionState,
            final_bit: bool,
            index: usize,
            buffered: usize,
        ) -> WriteStep;
        fn read_input(state: &mut CompressionState, frame: Header) -> InputAction;
        fn read_output(
            state: &mut CompressionState,
            final_bit: bool,
            buffered: usize,
            did_drain: bool,
            drained: usize,
            batch_bytes: &mut usize,
        ) -> ReadStep;
    }
}

use ffi::{
    CompressionState, Header, InputAction, Message, Prediction, ReadAction, ReadStep, WriteAction,
    WriteStep,
};

const CONTINUATION: i32 = 0;
const TEXT: i32 = 1;
const BINARY: i32 = 2;

fn new_compression_state(chunk_size: usize) -> CompressionState {
    CompressionState {
        chunk_size,
        read_mode: Message::Idle,
        read_opcode: CONTINUATION,
        write_mode: Message::Idle,
        write_opcode: CONTINUATION,
        trial_first_frame: 0,
        trial_length: 0,
    }
}

fn codec_input(final_bit: bool) -> InputAction {
    if final_bit {
        InputAction::Finish
    } else {
        InputAction::Feed
    }
}

fn write_input(
    state: &mut CompressionState,
    frame: Header,
    index: usize,
    last_in_batch: bool,
    prediction: Prediction,
) -> InputAction {
    debug_assert!(!frame.reserved1);
    // Trial indices refer to the current batch. A codec error can leave the
    // previous trial unfinished, so reject a new batch in that state.
    if index == 0 && state.write_mode == Message::Trial {
        return InputAction::ProtocolError;
    }
    let is_data = matches!(frame.opcode, CONTINUATION | TEXT | BINARY);
    if is_data && state.write_mode == Message::Idle {
        state.write_mode = match prediction {
            Prediction::Unknown => return InputAction::Predict,
            Prediction::Deflate => Message::Compressed,
            Prediction::Original => Message::Plain,
            Prediction::Trial => {
                state.trial_first_frame = index;
                state.trial_length = 0;
                Message::Trial
            }
            _ => return InputAction::ProtocolError,
        };
        debug_assert!(matches!(frame.opcode, TEXT | BINARY));
        state.write_opcode = frame.opcode;
    }

    // A trial predictor promises this batch contains the entire message.
    if state.write_mode == Message::Trial && last_in_batch && !(is_data && frame.final_bit) {
        return InputAction::ProtocolError;
    }
    if !is_data {
        return InputAction::Pass;
    }
    match state.write_mode {
        Message::Plain => {
            if frame.final_bit {
                state.write_mode = Message::Idle;
            }
            InputAction::Original
        }
        Message::Compressed => codec_input(frame.final_bit),
        Message::Trial => {
            debug_assert_eq!(index == state.trial_first_frame, frame.opcode != CONTINUATION);
            state.trial_length = state.trial_length.saturating_add(frame.payload_length);
            codec_input(frame.final_bit)
        }
        _ => InputAction::ProtocolError,
    }
}

fn write_output(
    state: &mut CompressionState,
    final_bit: bool,
    index: usize,
    buffered: usize,
) -> WriteStep {
    let trial = state.write_mode == Message::Trial;
    let header = Header {
        payload_length: buffered as u64,
        opcode: state.write_opcode,
        final_bit,
        reserved1: state.write_opcode != CONTINUATION,
    };
    if !final_bit {
        if trial {
            return WriteStep { action: WriteAction::Hold, header, first_frame: index };
        }
        if buffered < state.chunk_size {
            return WriteStep { action: WriteAction::Drop, header, first_frame: index };
        }
    } else {
        state.write_mode = Message::Idle;
    }

    state.write_opcode = CONTINUATION;
    let action = if trial && state.trial_length <= header.payload_length {
        WriteAction::EmitOriginals
    } else {
        WriteAction::Emit
    };
    let first_frame = if trial { state.trial_first_frame } else { index };
    WriteStep { action, header, first_frame }
}

fn read_input(state: &mut CompressionState, frame: Header) -> InputAction {
    if !matches!(frame.opcode, CONTINUATION | TEXT | BINARY) {
        return InputAction::Pass;
    }
    if state.read_mode == Message::Idle {
        state.read_mode = if frame.reserved1 { Message::Compressed } else { Message::Plain };
        state.read_opcode = frame.opcode;
    } else if frame.reserved1 {
        return InputAction::ProtocolError;
    }
    if state.read_mode == Message::Compressed {
        return codec_input(frame.final_bit);
    }
    if frame.final_bit {
        state.read_mode = Message::Idle;
    }
    InputAction::Pass
}

// First called after feeding or resuming a frame, then after each drain.
// A drain may refill the inflater with queued compressed input, so use the
// new buffered count to decide FIN and whether to yield to the consumer.
fn read_output(
    state: &mut CompressionState,
    final_bit: bool,
    buffered: usize,
    did_drain: bool,
    drained: usize,
    batch_bytes: &mut usize,
) -> ReadStep {
    debug_assert!(state.read_mode == Message::Compressed);
    let mut step =
        ReadStep { action: ReadAction::Advance, header: Header::default(), drain_size: 0 };
    let budget = 2 * state.chunk_size;
    let finished = did_drain && final_bit && buffered == 0;
    if did_drain {
        *batch_bytes += drained;
        step.header = Header {
            payload_length: drained as u64,
            opcode: state.read_opcode,
            final_bit: finished,
            reserved1: false,
        };
        state.read_opcode = CONTINUATION;
        if !finished && *batch_bytes + buffered >= budget {
            step.action = ReadAction::Suspend;
            return step;
        }
    }
    if finished {
        state.read_mode = Message::Idle;
    } else if buffered >= state.chunk_size || final_bit {
        step.action = ReadAction::Drain;
        step.drain_size = buffered.min(state.chunk_size);
        return step;
    }
    if *batch_bytes >= budget {
        step.action = ReadAction::Return;
    }
    step
}
