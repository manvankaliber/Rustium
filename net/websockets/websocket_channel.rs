// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

mod websocket_adapter_state;
mod websocket_handshake_state;

// Owns protocol state and computes actions for the native transport shell. The caller makes no callbacks while borrowing
// this object, so callbacks may synchronously destroy the enclosing channel.
#[cxx::bridge(namespace = "net::websocket_channel")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum DataAction {
        Forward,
        Suppress,
        UnexpectedContinuation,
        PreviousMessageUnfinished,
        InvalidUtf8,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum FrameAction {
        Masked,
        Reserved,
        AfterClose,
        Data,
        Ping,
        Pong,
        Close,
        Unknown,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum StartClose {
        Ignore,
        Respond,
        AbortConnect,
        Send,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum ClosePayload {
        Original,
        EmptyReason,
        InternalError,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum ReceivedClose {
        ServerInitiated,
        Acknowledged,
        Unexpected,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum ReadAction {
        Frames,
        ProtocolError,
        Drop,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum DropAction {
        Abnormal,
        ReceivedClean,
        ReceivedUnclean,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum WriteAction {
        Continue,
        Restart,
        Notify,
        Drop,
    }

    struct DataResult {
        action: DataAction,
        opcode: i32,
    }

    extern "Rust" {
        type MessageState;
        fn new_message_state() -> Box<MessageState>;
        fn read_action(success: bool, protocol_error: bool) -> ReadAction;
        fn drop_action(connection_closed: bool, received: bool) -> DropAction;
        fn write_action(success: bool, queued: bool, synchronous: bool) -> WriteAction;
        fn start_close(self: &MessageState, received: bool) -> StartClose;
        fn close_payload(code: u16, reason: &[u8]) -> ClosePayload;
        fn received_close(self: &MessageState) -> ReceivedClose;
        fn in_closing_state(self: &MessageState) -> bool;
        fn state(self: &MessageState) -> u8;
        fn set_state(self: &mut MessageState, state: u8);
        fn classify(self: &MessageState, masked: bool, reserved: bool, opcode: i32) -> FrameAction;
        fn incoming(
            self: &mut MessageState,
            opcode: i32,
            final_bit: bool,
            payload: &[u8],
        ) -> DataResult;
        fn outgoing(self: &mut MessageState, opcode: i32, final_bit: bool, payload: &[u8]) -> bool;
    }
}

use ffi::{
    ClosePayload, DataAction, DataResult, DropAction, FrameAction, ReadAction, ReceivedClose,
    StartClose, WriteAction,
};

// RFC 3629 validation with the same three states as StreamingUtf8Validator.
// min/max constrain the first continuation of E0, ED, F0 and F4, rejecting
// overlong sequences, surrogates and codepoints above U+10FFFF immediately.
#[derive(Default)]
struct Utf8 {
    remaining: u8,
    min: u8,
    max: u8,
    invalid: bool,
}

impl Utf8 {
    fn add(&mut self, data: &[u8], final_bit: bool) -> bool {
        for &b in data {
            if self.invalid {
                break;
            }
            if self.remaining != 0 {
                if b < self.min || b > self.max {
                    self.invalid = true;
                    break;
                }
                self.remaining -= 1;
                self.min = 0x80;
                self.max = 0xbf;
            } else {
                let (remaining, min, max) = match b {
                    0x00..=0x7f => continue,
                    0xc2..=0xdf => (1, 0x80, 0xbf),
                    0xe0 => (2, 0xa0, 0xbf),
                    0xe1..=0xec | 0xee..=0xef => (2, 0x80, 0xbf),
                    0xed => (2, 0x80, 0x9f),
                    0xf0 => (3, 0x90, 0xbf),
                    0xf1..=0xf3 => (3, 0x80, 0xbf),
                    0xf4 => (3, 0x80, 0x8f),
                    _ => {
                        self.invalid = true;
                        break;
                    }
                };
                self.remaining = remaining;
                self.min = min;
                self.max = max;
            }
        }
        !self.invalid && (!final_bit || self.remaining == 0)
    }
}

pub struct MessageState {
    channel_state: u8,
    incoming_utf8: Utf8,
    outgoing_utf8: Utf8,
    receiving_text: bool,
    sending_text: bool,
    expecting_continuation: bool,
    initial_forwarded: bool,
}

fn new_message_state() -> Box<MessageState> {
    Box::new(MessageState {
        channel_state: 0,
        incoming_utf8: Utf8::default(),
        outgoing_utf8: Utf8::default(),
        receiving_text: false,
        sending_text: false,
        expecting_continuation: false,
        initial_forwarded: false,
    })
}

fn read_action(success: bool, protocol_error: bool) -> ReadAction {
    if success {
        ReadAction::Frames
    } else if protocol_error {
        ReadAction::ProtocolError
    } else {
        ReadAction::Drop
    }
}

fn drop_action(connection_closed: bool, received: bool) -> DropAction {
    if !received {
        DropAction::Abnormal
    } else if connection_closed {
        DropAction::ReceivedClean
    } else {
        DropAction::ReceivedUnclean
    }
}

fn write_action(success: bool, queued: bool, synchronous: bool) -> WriteAction {
    if !success {
        WriteAction::Drop
    } else if !queued {
        WriteAction::Notify
    } else if synchronous {
        WriteAction::Continue
    } else {
        WriteAction::Restart
    }
}

fn close_payload(code: u16, reason: &[u8]) -> ClosePayload {
    if !(1000..=4999).contains(&code)
        || code == 1006
        || (1014..3000).contains(&code)
        || reason.len() > 123
    {
        return ClosePayload::InternalError;
    }
    if !Utf8::default().add(reason, true) {
        return ClosePayload::EmptyReason;
    }
    ClosePayload::Original
}

impl MessageState {
    fn in_closing_state(&self) -> bool {
        matches!(self.channel_state, 3 | 5 | 6)
    }

    fn start_close(&self, received: bool) -> StartClose {
        if self.in_closing_state() {
            StartClose::Ignore
        } else if received {
            StartClose::Respond
        } else if self.channel_state == 1 {
            StartClose::AbortConnect
        } else {
            StartClose::Send
        }
    }

    fn received_close(&self) -> ReceivedClose {
        match self.channel_state {
            2 => ReceivedClose::ServerInitiated,
            3 => ReceivedClose::Acknowledged,
            _ => ReceivedClose::Unexpected,
        }
    }

    fn state(&self) -> u8 {
        self.channel_state
    }

    fn set_state(&mut self, state: u8) {
        // Values are the private WebSocketChannel::State ordinal values.
        assert!(state <= 6);
        self.channel_state = state;
    }

    fn classify(&self, masked: bool, reserved: bool, opcode: i32) -> FrameAction {
        if masked {
            return FrameAction::Masked;
        }
        if reserved {
            return FrameAction::Reserved;
        }
        if self.channel_state == 5 {
            return FrameAction::AfterClose;
        }
        match opcode {
            0..=2 => FrameAction::Data,
            8 => FrameAction::Close,
            9 => FrameAction::Ping,
            10 => FrameAction::Pong,
            _ => FrameAction::Unknown,
        }
    }

    fn incoming(&mut self, opcode: i32, final_bit: bool, payload: &[u8]) -> DataResult {
        let continuation = opcode == 0;
        if continuation != self.expecting_continuation {
            return DataResult {
                action: if continuation {
                    DataAction::UnexpectedContinuation
                } else {
                    DataAction::PreviousMessageUnfinished
                },
                opcode,
            };
        }
        self.expecting_continuation = !final_bit;
        let output_opcode = if !self.initial_forwarded && continuation {
            if self.receiving_text {
                1
            } else {
                2
            }
        } else {
            opcode
        };
        if opcode == 1 || (continuation && self.receiving_text) {
            if !self.incoming_utf8.add(payload, final_bit) {
                return DataResult { action: DataAction::InvalidUtf8, opcode };
            }
            self.receiving_text = !final_bit;
        }
        if payload.is_empty() && !final_bit {
            return DataResult { action: DataAction::Suppress, opcode: output_opcode };
        }
        self.initial_forwarded = !final_bit;
        DataResult { action: DataAction::Forward, opcode: output_opcode }
    }

    fn outgoing(&mut self, opcode: i32, final_bit: bool, payload: &[u8]) -> bool {
        if opcode == 1 || (opcode == 0 && self.sending_text) {
            if !self.outgoing_utf8.add(payload, final_bit) {
                return false;
            }
            self.sending_text = !final_bit;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_completion_actions() {
        assert_eq!(read_action(true, false), ReadAction::Frames);
        assert_eq!(read_action(false, true), ReadAction::ProtocolError);
        assert_eq!(read_action(false, false), ReadAction::Drop);
        assert_eq!(drop_action(true, false), DropAction::Abnormal);
        assert_eq!(drop_action(true, true), DropAction::ReceivedClean);
        assert_eq!(drop_action(false, true), DropAction::ReceivedUnclean);
        assert_eq!(write_action(true, true, true), WriteAction::Continue);
        assert_eq!(write_action(true, true, false), WriteAction::Restart);
        assert_eq!(write_action(true, false, false), WriteAction::Notify);
        assert_eq!(write_action(false, true, true), WriteAction::Drop);
    }

    #[test]
    fn close_actions_and_payload_boundaries() {
        let mut s = new_message_state();
        s.set_state(1);
        assert_eq!(s.start_close(false), StartClose::AbortConnect);
        s.set_state(2);
        assert_eq!(s.start_close(false), StartClose::Send);
        assert_eq!(s.start_close(true), StartClose::Respond);
        assert_eq!(s.received_close(), ReceivedClose::ServerInitiated);
        s.set_state(3);
        assert_eq!(s.start_close(true), StartClose::Ignore);
        assert_eq!(s.received_close(), ReceivedClose::Acknowledged);
        for code in [1000, 1005, 1007, 1013, 3000, 4999] {
            assert_eq!(close_payload(code, b""), ClosePayload::Original);
        }
        for code in [0, 999, 1006, 1014, 2999, 5000, 65535] {
            assert_eq!(close_payload(code, b""), ClosePayload::InternalError);
        }
        assert_eq!(close_payload(1000, &[b'a'; 123]), ClosePayload::Original);
        assert_eq!(close_payload(1000, &[b'a'; 124]), ClosePayload::InternalError);
        assert_eq!(close_payload(1000, &[0xff]), ClosePayload::EmptyReason);
    }

    #[test]
    fn frame_validation_precedence_and_close_wait() {
        let mut s = new_message_state();
        s.set_state(5);
        assert_eq!(s.classify(true, true, 9), FrameAction::Masked);
        assert_eq!(s.classify(false, true, 9), FrameAction::Reserved);
        assert_eq!(s.classify(false, false, 9), FrameAction::AfterClose);
        s.set_state(2);
        assert_eq!(s.classify(false, false, 0), FrameAction::Data);
        assert_eq!(s.classify(false, false, 9), FrameAction::Ping);
        assert_eq!(s.classify(false, false, 11), FrameAction::Unknown);
    }

    #[test]
    fn suppressed_empty_first_frames_preserve_message_type() {
        for opcode in [1, 2] {
            let mut s = new_message_state();
            assert_eq!(s.incoming(opcode, false, b"").action, DataAction::Suppress);
            assert_eq!(s.incoming(0, false, b"").action, DataAction::Suppress);
            let result = s.incoming(0, false, b"a");
            assert_eq!((result.action, result.opcode), (DataAction::Forward, opcode));
            let result = s.incoming(0, true, b"b");
            assert_eq!((result.action, result.opcode), (DataAction::Forward, 0));
            assert_eq!(s.incoming(1, true, b"").action, DataAction::Forward);
        }
    }

    #[test]
    fn continuation_order_and_split_utf8() {
        let mut s = new_message_state();
        assert_eq!(s.incoming(0, true, b"").action, DataAction::UnexpectedContinuation);
        assert_eq!(s.incoming(1, false, &[0xf0, 0x9f]).action, DataAction::Forward);
        assert_eq!(s.incoming(2, true, b"").action, DataAction::PreviousMessageUnfinished);
        assert_eq!(s.incoming(0, true, &[0x92, 0xa9]).action, DataAction::Forward);
        assert!(s.outgoing(1, false, &[0xe2]));
        assert!(!s.outgoing(0, true, &[0x82]));
    }

    #[test]
    fn every_two_byte_prefix_matches_rust_utf8() {
        for a in 0..=255 {
            for b in 0..=255 {
                let bytes = [a as u8, b as u8];
                for split in 0..=2 {
                    let mut v = Utf8::default();
                    let first = &bytes[..split];
                    let first_expected = match std::str::from_utf8(first) {
                        Ok(_) => true,
                        Err(e) => e.error_len().is_none(),
                    };
                    assert_eq!(v.add(first, false), first_expected, "{bytes:?} split {split}");
                    assert_eq!(v.add(&bytes[split..], true), std::str::from_utf8(&bytes).is_ok(),
                               "{bytes:?} split {split}");
                }
            }
        }
    }

    #[test]
    fn utf8_boundaries_and_prefixes() {
        for valid in [
            &[0xc2, 0x80][..],
            &[0xe0, 0xa0, 0x80],
            &[0xed, 0x9f, 0xbf],
            &[0xf0, 0x90, 0x80, 0x80],
            &[0xf4, 0x8f, 0xbf, 0xbf],
        ] {
            for split in 0..=valid.len() {
                let mut v = Utf8::default();
                assert!(v.add(&valid[..split], false));
                assert!(v.add(&valid[split..], true));
            }
        }
        for invalid in [
            &[0xc0, 0x80][..],
            &[0xe0, 0x9f, 0xbf],
            &[0xed, 0xa0, 0x80],
            &[0xf0, 0x8f, 0xbf, 0xbf],
            &[0xf4, 0x90, 0x80, 0x80],
            &[0x80],
            &[0xf5],
            &[0xe2, 0x82],
        ] {
            let mut v = Utf8::default();
            assert!(!v.add(invalid, true));
        }
        let mut v = Utf8::default();
        assert!(!v.add(&[0xff], false));
        assert!(!v.add(b"valid", true));
    }
}
