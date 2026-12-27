// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[allow(dead_code)]
#[path = "../base/net_error_rust_ids.rs"]
mod errors;

mod delayed_datagram;
mod delayed_stream;
mod socket_bio;
mod socket_io;
mod socket_posix;
mod socket_shaping;
mod socket_tls;
mod socket_windows;
