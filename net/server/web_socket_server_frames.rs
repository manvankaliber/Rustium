// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::web_socket_server_frames")]
mod ffi {
    // Match net::WebSocketParseResult.
    #[repr(u8)]
    enum FrameResult {
        Final = 0,
        Middle = 1,
        Ping = 2,
        Pong = 3,
        Incomplete = 4,
        Close = 5,
        Error = 6,
    }

    struct DecodedFrame {
        result: FrameResult,
        consumed: usize,
        payload: Vec<u8>,
        inflate: bool,
    }

    enum ReplyAction {
        None,
        Error,
        Pong,
        Close,
    }

    struct ReadReply {
        action: ReplyAction,
        wire: Vec<u8>,
    }

    enum SendAction {
        Ignore,
        Text,
        Pong,
        Unsupported,
    }

    extern "Rust" {
        type FrameDecoder;
        fn new_decoder(client_frames: bool) -> Box<FrameDecoder>;
        fn decode_frame(self: &mut FrameDecoder, input: &[u8]) -> DecodedFrame;
        fn encode_frame(payload: &[u8], masking_key: i32, compressed: bool, opcode: u8) -> Vec<u8>;
        fn read_reply(result: FrameResult, ping_payload: &[u8], has_annotation: bool) -> ReadReply;
        fn send_action(closed: bool, opcode: i32) -> SendAction;
    }
}

use ffi::{DecodedFrame, FrameResult, ReadReply, ReplyAction, SendAction};

const FIN: u8 = 0x80;
const RSV1: u8 = 0x40;
const RSV2_AND_RSV3: u8 = 0x30;
const OPCODE_MASK: u8 = 0x0f;
const MASK: u8 = 0x80;
const LENGTH_MASK: u8 = 0x7f;
const LENGTH_16: u8 = 126;
const LENGTH_64: u8 = 127;
const MASK_BYTES: usize = 4;

const CONTINUATION: u8 = 0x0;
const TEXT: u8 = 0x1;
const CLOSE: u8 = 0x8;
const PING: u8 = 0x9;
const PONG: u8 = 0xa;

struct IncomingFrame<'a> {
    result: FrameResult,
    consumed: usize,
    payload: &'a [u8],
    mask: Option<&'a [u8]>,
    compressed: bool,
}

impl<'a> IncomingFrame<'a> {
    fn parse(input: &'a [u8], client_frames: bool) -> Result<Self, FrameResult> {
        let [first, second, remaining @ ..] = input else {
            return Err(FrameResult::Incomplete);
        };

        if first & RSV2_AND_RSV3 != 0 {
            return Err(FrameResult::Error);
        }
        let result = match first & OPCODE_MASK {
            CONTINUATION | TEXT if first & FIN != 0 => FrameResult::Final,
            CONTINUATION | TEXT => FrameResult::Middle,
            CLOSE => FrameResult::Close,
            PING => FrameResult::Ping,
            PONG => FrameResult::Pong,
            _ => return Err(FrameResult::Error),
        };
        let masked = second & MASK != 0;
        if client_frames && !masked {
            return Err(FrameResult::Error);
        }

        let (payload_len, content) = match second & LENGTH_MASK {
            LENGTH_16 => {
                let [a, b, content @ ..] = remaining else {
                    return Err(FrameResult::Incomplete);
                };
                (u64::from(u16::from_be_bytes([*a, *b])), content)
            }
            LENGTH_64 => {
                let [a, b, c, d, e, f, g, h, content @ ..] = remaining else {
                    return Err(FrameResult::Incomplete);
                };
                (u64::from_be_bytes([*a, *b, *c, *d, *e, *f, *g, *h]), content)
            }
            len => (u64::from(len), remaining),
        };
        if payload_len > i64::MAX as u64 {
            return Err(FrameResult::Error);
        }
        let mask_len = if masked { MASK_BYTES } else { 0 };
        let total_len =
            usize::try_from(payload_len + mask_len as u64).map_err(|_| FrameResult::Error)?;
        let frame_data = content.get(..total_len).ok_or(FrameResult::Incomplete)?;
        let (mask, payload) = frame_data.split_at(mask_len);

        Ok(Self {
            result,
            consumed: input.len() - content.len() + total_len,
            payload,
            mask: masked.then_some(mask),
            compressed: first & RSV1 != 0,
        })
    }

    fn append_payload(&self, out: &mut Vec<u8>) {
        if let Some(mask) = self.mask {
            append_masked(out, self.payload, mask);
        } else {
            out.extend_from_slice(self.payload);
        }
    }
}

fn append_masked(out: &mut Vec<u8>, payload: &[u8], mask: &[u8]) {
    out.extend(payload.iter().zip(mask.iter().cycle()).map(|(&byte, &key)| byte ^ key));
}

struct PendingMessage {
    payload: Vec<u8>,
    compressed: bool,
}

struct FrameDecoder {
    client_frames: bool,
    pending: Option<PendingMessage>,
}

fn new_decoder(client_frames: bool) -> Box<FrameDecoder> {
    Box::new(FrameDecoder { client_frames, pending: None })
}

impl FrameDecoder {
    fn decode_frame(&mut self, input: &[u8]) -> DecodedFrame {
        let frame = match IncomingFrame::parse(input, self.client_frames) {
            Ok(frame) => frame,
            Err(result) => {
                return DecodedFrame { result, consumed: 0, payload: Vec::new(), inflate: false };
            }
        };
        let mut decoded = DecodedFrame {
            result: frame.result,
            consumed: frame.consumed,
            payload: Vec::new(),
            inflate: false,
        };
        match frame.result {
            FrameResult::Final | FrameResult::Middle => {
                // A zero-length first fragment still sets the message's RSV1 state.
                let pending = self.pending.get_or_insert_with(|| PendingMessage {
                    payload: Vec::new(),
                    compressed: frame.compressed,
                });
                frame.append_payload(&mut pending.payload);
                if frame.result == FrameResult::Final {
                    let message = self.pending.take().unwrap();
                    decoded.payload = message.payload;
                    decoded.inflate = message.compressed;
                }
            }
            FrameResult::Ping => frame.append_payload(&mut decoded.payload),
            _ => {}
        }
        decoded
    }
}

fn encode_frame(payload: &[u8], masking_key: i32, compressed: bool, opcode: u8) -> Vec<u8> {
    let mask_flag = if masking_key == 0 { 0 } else { MASK };
    let rsv1 = if compressed { RSV1 } else { 0 };
    let mut frame = Vec::new();
    frame.push(FIN | opcode | rsv1);
    let len = payload.len();
    match len {
        0..=125 => frame.push(len as u8 | mask_flag),
        126..=65535 => {
            frame.push(LENGTH_16 | mask_flag);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        }
        _ => {
            frame.push(LENGTH_64 | mask_flag);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
    }

    if masking_key == 0 {
        frame.extend_from_slice(payload);
    } else {
        // The existing API uses the native byte representation of the int key.
        let mask = masking_key.to_ne_bytes();
        frame.reserve(MASK_BYTES + len);
        frame.extend_from_slice(&mask);
        append_masked(&mut frame, payload, &mask);
    }
    frame
}

fn read_reply(result: FrameResult, ping_payload: &[u8], has_annotation: bool) -> ReadReply {
    let (action, wire) = match result {
        FrameResult::Ping if has_annotation => {
            (ReplyAction::Pong, encode_frame(ping_payload, 0, false, PONG))
        }
        FrameResult::Ping => (ReplyAction::Error, Vec::new()),
        // Respond to a peer-initiated close with status 1000 (normal closure).
        FrameResult::Close => {
            (ReplyAction::Close, encode_frame(&1000u16.to_be_bytes(), 0, false, CLOSE))
        }
        _ => (ReplyAction::None, Vec::new()),
    };
    ReadReply { action, wire }
}

fn send_action(closed: bool, opcode: i32) -> SendAction {
    if closed {
        return SendAction::Ignore;
    }
    match opcode {
        code if code == i32::from(TEXT) => SendAction::Text,
        code if code == i32::from(PONG) => SendAction::Pong,
        _ => SendAction::Unsupported,
    }
}
