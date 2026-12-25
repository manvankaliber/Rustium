// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::websocket_protocol")]
mod ffi {
    #[repr(u8)]
    #[derive(PartialEq, Eq)]
    enum Phase {
        FreshlyConstructed,
        Connecting,
        Connected,
        SendClosed,
        // Transient phase while sending the reply to a peer-initiated close.
        RecvClosed,
        CloseWait,
        Closed,
    }

    enum StartClose {
        Ignore,
        Respond,
        AbortConnect,
        Send,
    }

    enum ReceiveClose {
        Initiate,
        Acknowledge,
        Unexpected,
    }

    enum FrameAction {
        Masked,
        Reserved,
        AfterClose,
        Unknown,
        Ping,
        IgnorePing,
        Pong,
        Close,
        DataWhileClosing,
        DataAfterPeerClose,
        UnexpectedContinuation,
        UnfinishedMessage,
        InvalidText,
        SkipEmptyFragment,
        Data,
    }

    struct FrameDecision {
        action: FrameAction,
        opcode: i32,
    }

    struct CloseSelection {
        code: u16,
        include_reason: bool,
    }

    struct CloseHeader {
        bytes: [u8; 2],
        size: usize,
    }

    struct CloseResult {
        code: u16,
        was_clean: bool,
    }

    extern "Rust" {
        type ChannelProtocol;

        fn new_channel_protocol() -> Box<ChannelProtocol>;
        fn send_data(self: &mut ChannelProtocol, opcode: i32, fin: bool, bytes: &[u8]) -> bool;
        fn receive_frame(
            self: &mut ChannelProtocol,
            phase: Phase,
            peer_closed: bool,
            opcode: i32,
            fin: bool,
            masked: bool,
            reserved: bool,
            bytes: &[u8],
        ) -> FrameDecision;

        fn frame_type(opcode: i32) -> &'static str;
        fn in_closing_state(phase: Phase) -> bool;
        fn start_close(phase: Phase, peer_closed: bool) -> StartClose;
        fn receive_close(phase: Phase) -> ReceiveClose;
        fn select_close(code: u16, reason: &[u8]) -> CloseSelection;
        fn encode_close_header(code: u16, reason_len: usize) -> CloseHeader;
        fn close_result(peer_closed: bool, peer_code: u16, clean_transport: bool) -> CloseResult;
    }
}

use ffi::{
    CloseHeader, CloseResult, CloseSelection, FrameAction, FrameDecision, Phase, ReceiveClose,
    StartClose,
};

const CONTINUATION: i32 = 0;
const TEXT: i32 = 1;
const BINARY: i32 = 2;
const CLOSE: i32 = 8;
const PING: i32 = 9;
const PONG: i32 = 10;

const NO_STATUS: u16 = 1005;
const ABNORMAL_CLOSURE: u16 = 1006;
const INTERNAL_ERROR: u16 = 1011;
const MAX_CLOSE_REASON: usize = 123;

#[derive(Default)]
struct StreamingUtf8 {
    // At most one UTF-8 scalar straddles the boundary between two fragments.
    pending: [u8; 4],
    len: usize,
    invalid: bool,
}

impl StreamingUtf8 {
    fn accept(&mut self, mut bytes: &[u8], fin: bool) -> bool {
        if self.invalid {
            return false;
        }
        while self.len != 0 {
            let Some((&next, rest)) = bytes.split_first() else {
                return !fin;
            };
            bytes = rest;
            self.pending[self.len] = next;
            self.len += 1;
            match std::str::from_utf8(&self.pending[..self.len]) {
                Ok(_) => self.len = 0,
                Err(error) if error.error_len().is_none() => {}
                Err(_) => {
                    self.invalid = true;
                    return false;
                }
            }
        }

        match std::str::from_utf8(bytes) {
            Ok(_) => true,
            Err(error) if !fin && error.error_len().is_none() => {
                let tail = &bytes[error.valid_up_to()..];
                self.pending[..tail.len()].copy_from_slice(tail);
                self.len = tail.len();
                true
            }
            Err(error) => {
                self.invalid = error.error_len().is_some();
                false
            }
        }
    }
}

#[derive(Default)]
pub struct ChannelProtocol {
    outgoing_text: bool,
    outgoing_utf8: StreamingUtf8,
    incoming_opcode: Option<i32>,
    incoming_utf8: StreamingUtf8,
    initial_frame_forwarded: bool,
}

fn new_channel_protocol() -> Box<ChannelProtocol> {
    Box::new(ChannelProtocol::default())
}

impl ChannelProtocol {
    fn send_data(&mut self, opcode: i32, fin: bool, bytes: &[u8]) -> bool {
        if opcode == TEXT || (opcode == CONTINUATION && self.outgoing_text) {
            if !self.outgoing_utf8.accept(bytes, fin) {
                return false;
            }
            self.outgoing_text = !fin;
        }
        true
    }

    fn receive_frame(
        &mut self,
        phase: Phase,
        peer_closed: bool,
        opcode: i32,
        fin: bool,
        masked: bool,
        reserved: bool,
        bytes: &[u8],
    ) -> FrameDecision {
        use FrameAction as Action;

        let action = if masked {
            Action::Masked
        } else if reserved {
            Action::Reserved
        } else if phase == Phase::CloseWait {
            Action::AfterClose
        } else {
            match opcode {
                CONTINUATION | TEXT | BINARY => {
                    return self.receive_data(phase, peer_closed, opcode, fin, bytes);
                }
                CLOSE => Action::Close,
                PING if phase == Phase::Connected => Action::Ping,
                PING => Action::IgnorePing,
                PONG => Action::Pong,
                _ => Action::Unknown,
            }
        };
        FrameDecision { action, opcode }
    }

    fn receive_data(
        &mut self,
        phase: Phase,
        peer_closed: bool,
        opcode: i32,
        fin: bool,
        bytes: &[u8],
    ) -> FrameDecision {
        use FrameAction as Action;

        let action = if phase != Phase::Connected {
            Action::DataWhileClosing
        } else if peer_closed {
            Action::DataAfterPeerClose
        } else {
            let message_opcode = match (opcode, self.incoming_opcode) {
                (CONTINUATION, Some(previous)) => previous,
                (CONTINUATION, None) => {
                    return FrameDecision { action: Action::UnexpectedContinuation, opcode };
                }
                (_, Some(_)) => return FrameDecision { action: Action::UnfinishedMessage, opcode },
                (_, None) => opcode,
            };
            self.incoming_opcode = (!fin).then_some(message_opcode);
            if message_opcode == TEXT && !self.incoming_utf8.accept(bytes, fin) {
                Action::InvalidText
            } else if bytes.is_empty() && !fin {
                Action::SkipEmptyFragment
            } else {
                // A skipped empty initial fragment does not communicate the
                // message type to the renderer. Forward it with the first data.
                let forwarded_opcode =
                    if self.initial_frame_forwarded { opcode } else { message_opcode };
                self.initial_frame_forwarded = !fin;
                return FrameDecision { action: Action::Data, opcode: forwarded_opcode };
            }
        };
        FrameDecision { action, opcode }
    }
}

fn frame_type(opcode: i32) -> &'static str {
    match opcode {
        CONTINUATION | TEXT | BINARY => "Data frame",
        CLOSE => "Close",
        PING => "Ping",
        PONG => "Pong",
        _ => "Unknown frame type",
    }
}

fn in_closing_state(phase: Phase) -> bool {
    matches!(phase, Phase::SendClosed | Phase::CloseWait | Phase::Closed)
}

fn start_close(phase: Phase, peer_closed: bool) -> StartClose {
    if in_closing_state(phase) {
        StartClose::Ignore
    } else if peer_closed {
        StartClose::Respond
    } else if phase == Phase::Connecting {
        StartClose::AbortConnect
    } else {
        StartClose::Send
    }
}

fn receive_close(phase: Phase) -> ReceiveClose {
    match phase {
        Phase::Connected => ReceiveClose::Initiate,
        Phase::SendClosed => ReceiveClose::Acknowledge,
        _ => ReceiveClose::Unexpected,
    }
}

fn select_close(code: u16, reason: &[u8]) -> CloseSelection {
    // The renderer uses 1005 for an empty close payload. Its public API
    // accepts a narrower set of codes than the channel implementation.
    if !matches!(code, 1000..=1005 | 1007..=1013 | 3000..=4999) || reason.len() > MAX_CLOSE_REASON {
        return CloseSelection { code: INTERNAL_ERROR, include_reason: false };
    }
    CloseSelection { code, include_reason: std::str::from_utf8(reason).is_ok() }
}

fn encode_close_header(code: u16, reason_len: usize) -> CloseHeader {
    let size = if code == NO_STATUS { 0 } else { 2 + reason_len };
    CloseHeader { bytes: code.to_be_bytes(), size }
}

fn close_result(peer_closed: bool, peer_code: u16, clean_transport: bool) -> CloseResult {
    CloseResult {
        code: if peer_closed { peer_code } else { ABNORMAL_CLOSURE },
        was_clean: peer_closed && clean_transport,
    }
}
