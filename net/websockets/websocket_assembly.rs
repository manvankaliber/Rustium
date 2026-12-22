// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Share the frame codec's masking implementation with the parser.
#[allow(dead_code)]
mod websocket_frame_rust_core;

#[cxx::bridge(namespace = "net::websocket_assembly")]
mod ffi {
    #[derive(Clone, Copy)]
    struct Header {
        payload_length: u64,
        opcode: i32,
        final_bit: bool,
        reserved1: bool,
        reserved2: bool,
        reserved3: bool,
        masked: bool,
        masking_key: [u8; 4],
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        Pending,
        ProtocolError,
        ChunkPayload,
        BufferedPayload,
    }

    extern "Rust" {
        type Assembler;

        fn new_assembler() -> Box<Assembler>;
        fn reset(self: &mut Assembler);
        fn handle_chunk(
            self: &mut Assembler,
            has_header: bool,
            final_chunk: bool,
            header: &mut Header,
            payload: &mut [u8],
        ) -> Outcome;
        fn buffered_payload(self: &Assembler) -> &[u8];
    }
}

use ffi::{Header, Outcome};

const MAX_CONTROL_PAYLOAD: u64 = 125;
const CONTINUATION_OPCODE: i32 = 0;

#[derive(Clone, Copy)]
enum State {
    Initial,
    InProgress,
    Finished,
}

pub struct Assembler {
    state: State,
    current: Option<Header>,
    control_payload: Vec<u8>,
}

fn new_assembler() -> Box<Assembler> {
    Box::new(Assembler { state: State::Initial, current: None, control_payload: Vec::new() })
}

fn unmask(header: &Header, payload: &mut [u8]) {
    if header.masked {
        // The native assembler applied the key from offset zero for each
        // emitted data chunk, and once to the complete control payload.
        websocket_frame_rust_core::mask(header.masking_key, 0, payload);
    }
}

impl Assembler {
    fn reset(&mut self) {
        self.state = State::Initial;
        self.current = None;
        self.control_payload.clear();
    }

    fn handle_chunk(
        &mut self,
        has_header: bool,
        final_chunk: bool,
        header: &mut Header,
        payload: &mut [u8],
    ) -> Outcome {
        if matches!(self.state, State::Finished) {
            self.reset();
        }
        let first = matches!(self.state, State::Initial);
        if has_header {
            assert!(first && self.current.is_none());
            self.current = Some(*header);
        }
        let mut output = self.current.expect("first chunk must have a header");
        let control = match output.opcode {
            0..=7 => false,
            8..=15 => true,
            _ => panic!("opcode must fit in four bits"),
        };
        if control && (!output.final_bit || output.payload_length > MAX_CONTROL_PAYLOAD) {
            return Outcome::ProtocolError;
        }
        if !first && !final_chunk && payload.is_empty() {
            return Outcome::Pending;
        }

        self.state = if final_chunk { State::Finished } else { State::InProgress };
        if first && final_chunk {
            assert_eq!(output.payload_length, payload.len() as u64);
        } else if control {
            self.control_payload.extend_from_slice(payload);
            if !final_chunk {
                return Outcome::Pending;
            }
            assert_eq!(output.payload_length, self.control_payload.len() as u64);
            unmask(&output, &mut self.control_payload);
            *header = output;
            return Outcome::BufferedPayload;
        } else {
            if !first {
                // Synthesized continuations must not repeat RSV bits,
                // including the per-message compression bit (RFC 7692).
                output.opcode = CONTINUATION_OPCODE;
                output.reserved1 = false;
                output.reserved2 = false;
                output.reserved3 = false;
            }
            output.payload_length = payload.len() as u64;
            output.final_bit &= final_chunk;
        }
        unmask(&output, payload);
        *header = output;
        Outcome::ChunkPayload
    }

    fn buffered_payload(&self) -> &[u8] {
        &self.control_payload
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_split_data_as_continuation_frames() {
        let mut assembler = new_assembler();
        let mut header = Header {
            payload_length: 5,
            opcode: 2,
            final_bit: true,
            reserved1: true,
            reserved2: true,
            reserved3: true,
            masked: true,
            masking_key: [1, 2, 3, 4],
        };

        let mut first = [1, 2, 3];
        assert_eq!(
            assembler.handle_chunk(true, false, &mut header, &mut first),
            Outcome::ChunkPayload
        );
        assert_eq!(first, [0; 3]);
        assert_eq!((header.opcode, header.payload_length), (2, 3));
        assert!(!header.final_bit);
        assert!(header.reserved1 && header.reserved2 && header.reserved3);

        assert_eq!(assembler.handle_chunk(false, false, &mut header, &mut []), Outcome::Pending);
        let mut last = [1, 2];
        assert_eq!(
            assembler.handle_chunk(false, true, &mut header, &mut last),
            Outcome::ChunkPayload
        );
        assert_eq!(last, [0; 2]);
        assert_eq!((header.opcode, header.payload_length), (0, 2));
        assert!(header.final_bit && header.masked);
        assert!(!header.reserved1 && !header.reserved2 && !header.reserved3);
    }
}
