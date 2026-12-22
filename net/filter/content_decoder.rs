// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use super::gzip_header_parser::{State as Header, Status};

#[cxx::bridge(namespace = "net::content_decoder")]
mod ffi {
    enum Action {
        Skip,
        Inflate,
        Replay,
        Invalid,
    }

    struct Step {
        action: Action,
        consumed: usize,
    }

    extern "Rust" {
        fn encoding_type(encoding: &[u8]) -> u8;
        type Decoder;
        fn new_decoder(deflate: bool) -> Box<Decoder>;
        fn prepare(self: &mut Decoder, input: &[u8]) -> Step;
        fn replay_bytes(self: &Decoder) -> &[u8];
        fn retry_raw(self: &mut Decoder) -> bool;
        fn inflated(self: &mut Decoder, input: &[u8], used: usize, output: usize, finished: bool);
    }
}

// SourceStreamType is shared with the network service. Empty and unknown
// values both disable the entire decoding chain, but remain distinct here.
fn encoding_type(encoding: &[u8]) -> u8 {
    if encoding.eq_ignore_ascii_case(b"br") {
        0
    } else if encoding.eq_ignore_ascii_case(b"deflate") {
        1
    } else if encoding.eq_ignore_ascii_case(b"gzip") || encoding.eq_ignore_ascii_case(b"x-gzip") {
        2
    } else if encoding.eq_ignore_ascii_case(b"zstd") {
        3
    } else if encoding.is_empty() {
        5
    } else {
        4
    }
}

enum Phase {
    Header(Header),
    Probe,
    Body,
    Trailer,
}

struct Decoder {
    phase: Phase,
    // At most 999 input bytes can precede a decision about a zlib header.
    prefix: Vec<u8>,
    replay_at: usize,
}

fn new_decoder(deflate: bool) -> Box<Decoder> {
    Box::new(Decoder {
        phase: if deflate { Phase::Probe } else { Phase::Header(Header::default()) },
        prefix: Vec::new(),
        replay_at: 0,
    })
}

impl Decoder {
    fn prepare(&mut self, input: &[u8]) -> ffi::Step {
        use ffi::{Action, Step};
        match &mut self.phase {
            Phase::Header(parser) => {
                let mut consumed = 0;
                match parser.read_more(input, &mut consumed) {
                    Status::Invalid => Step { action: Action::Invalid, consumed: 0 },
                    Status::Incomplete => Step { action: Action::Skip, consumed: input.len() },
                    Status::Complete => {
                        self.phase = Phase::Body;
                        Step { action: Action::Skip, consumed }
                    }
                }
            }
            Phase::Body if self.replay_at < self.prefix.len() => {
                Step { action: Action::Replay, consumed: 0 }
            }
            Phase::Probe | Phase::Body => Step { action: Action::Inflate, consumed: 0 },
            Phase::Trailer => {
                // Like the native decoder, discard the eight gzip footer bytes
                // without checking them and ignore all trailing bytes. Raw
                // deflate has no footer and likewise ignores trailing bytes.
                Step { action: Action::Skip, consumed: input.len() }
            }
        }
    }

    fn replay_bytes(&self) -> &[u8] {
        &self.prefix[self.replay_at..]
    }

    fn retry_raw(&mut self) -> bool {
        if !matches!(self.phase, Phase::Probe) {
            return false;
        }
        // The failing chunk remains unconsumed. Only earlier chunks need
        // replaying after the caller resets zlib and inserts its dummy header.
        self.phase = Phase::Body;
        true
    }

    fn inflated(&mut self, input: &[u8], used: usize, output: usize, finished: bool) {
        if finished {
            self.phase = Phase::Trailer;
            self.prefix.clear();
            self.replay_at = 0;
        } else if matches!(self.phase, Phase::Probe) {
            if output != 0 || used >= 1000 - self.prefix.len() {
                self.prefix.clear();
                self.phase = Phase::Body;
            } else {
                self.prefix.extend_from_slice(&input[..used]);
            }
        } else if self.replay_at < self.prefix.len() {
            self.replay_at += used;
            if self.replay_at == self.prefix.len() {
                self.prefix.clear();
                self.replay_at = 0;
            }
        }
    }
}
