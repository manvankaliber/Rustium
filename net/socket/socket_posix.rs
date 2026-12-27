// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Linux UDP receive batching. No borrowed packet data
//! or callback is retained by the state machine.

use crate::errors::{ERR_CONTROL_MSG_TOO_BIG, ERR_MSG_TOO_BIG};
use ffi::{Batch, Packet};

#[cxx::bridge(namespace = "net::socket_posix")]
mod ffi {
    struct Packet {
        offset: usize,
        length: usize,
        error: i32,
    }
    struct Batch {
        error: i32,
        packets: Vec<Packet>,
    }

    extern "Rust" {
        fn gro_layout(
            bytes: usize,
            segment: usize,
            maximum: usize,
            truncated: bool,
            control_truncated: bool,
        ) -> Batch;
        fn mmsg_packet(
            index: usize,
            stride: usize,
            length: usize,
            truncated: bool,
            control_truncated: bool,
        ) -> Packet;
    }
}

fn truncation_error(truncated: bool, control_truncated: bool) -> i32 {
    if truncated {
        ERR_MSG_TOO_BIG
    } else if control_truncated {
        ERR_CONTROL_MSG_TOO_BIG
    } else {
        0
    }
}

fn mmsg_packet(
    index: usize,
    stride: usize,
    length: usize,
    truncated: bool,
    control_truncated: bool,
) -> Packet {
    let mut error = truncation_error(truncated, control_truncated);
    let offset = index.checked_mul(stride);
    if error == 0 && (length > stride || offset.and_then(|n| n.checked_add(length)).is_none()) {
        error = ERR_MSG_TOO_BIG;
    }
    Packet { offset: offset.unwrap_or(0), length, error }
}

fn gro_layout(
    bytes: usize,
    segment: usize,
    maximum: usize,
    truncated: bool,
    control_truncated: bool,
) -> Batch {
    let mut result =
        Batch { error: truncation_error(truncated, control_truncated), packets: Vec::new() };
    if result.error != 0 {
        return result;
    }
    // A zero-byte datagram is still a packet. Empty or missing ancillary
    // segment information means the payload is a single datagram.
    let stride = if bytes == 0 || segment == 0 { bytes } else { segment };
    if stride > maximum {
        result.error = ERR_MSG_TOO_BIG;
        return result;
    }
    let mut offset = 0;
    loop {
        let length = stride.min(bytes - offset);
        result.packets.push(Packet { offset, length, error: 0 });
        offset += length;
        if offset == bytes {
            break;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn datagrams_include_empty_and_partial_segments() {
        let empty = gro_layout(0, 2000, 1000, false, false);
        assert_eq!(empty.packets.len(),1);
        assert_eq!(empty.packets[0].length,0);
        let batch = gro_layout(2501, 1250, 1250, false, false);
        assert_eq!(batch.packets.iter().map(|p|(p.offset,p.length)).collect::<Vec<_>>(),[(0,1250),(1250,1250),(2500,1)]);
        assert_eq!(gro_layout(2000,0,1000,false,false).error,ERR_MSG_TOO_BIG);
        assert_eq!(gro_layout(10,1001,1000,false,false).error,ERR_MSG_TOO_BIG);
        assert_eq!(gro_layout(10,1,1,true,true).error,ERR_MSG_TOO_BIG);
        assert_eq!(mmsg_packet(2,100,50,false,true).error,ERR_CONTROL_MSG_TOO_BIG);
        assert_eq!(mmsg_packet(2,100,50,false,false).offset,200);
        assert_eq!(mmsg_packet(usize::MAX,2,1,false,false).error,ERR_MSG_TOO_BIG);
    }
}
