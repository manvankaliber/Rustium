// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use crate::errors::{
    ERR_DNS_MALFORMED_RESPONSE, ERR_DNS_SECURE_RESOLVER_HOSTNAME_RESOLUTION_FAILED, ERR_IO_PENDING,
};

const MAX_MESSAGE: u64 = 65_535;
const GROWTH: i32 = 16_384;

#[cxx::bridge(namespace = "net::dns_doh_body")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum ReadAction {
        Pending,
        Read,
        Finish,
    }

    struct ReadPlan {
        action: ReadAction,
        offset: i32,
        capacity: i32,
        error: i32,
    }

    extern "Rust" {
        type Body;
        fn new_body() -> Box<Body>;
        fn headers(
            self: &mut Body,
            transport_error: i32,
            hostname_error: bool,
            response_code: i32,
            content_type: &[u8],
            has_size: bool,
            size: u64,
        ) -> ReadPlan;
        fn body_read(self: &mut Body, bytes_read: i32) -> ReadPlan;
        fn body_size(self: &Body) -> usize;
    }
}

use ffi::{ReadAction, ReadPlan};

struct Body {
    read: i32,
    capacity: i32,
}

fn new_body() -> Box<Body> {
    Box::new(Body { read: 0, capacity: 0 })
}

impl Body {
    fn plan(&self, action: ReadAction, error: i32) -> ReadPlan {
        ReadPlan { action, offset: self.read, capacity: self.capacity, error }
    }

    fn headers(
        &mut self,
        transport_error: i32,
        hostname_error: bool,
        response_code: i32,
        content_type: &[u8],
        has_size: bool,
        size: u64,
    ) -> ReadPlan {
        if transport_error != 0 {
            let code = if hostname_error {
                ERR_DNS_SECURE_RESOLVER_HOSTNAME_RESOLUTION_FAILED
            } else {
                transport_error
            };
            return self.plan(ReadAction::Finish, code);
        }
        let size = if has_size { size } else { MAX_MESSAGE };
        if response_code != 200 || content_type != b"application/dns-message" || size > MAX_MESSAGE
        {
            return self.plan(ReadAction::Finish, ERR_DNS_MALFORMED_RESPONSE);
        }
        // Leave one extra byte so EOF can be observed when the size is exact.
        self.capacity = i32::try_from(size + 1).unwrap();
        self.plan(ReadAction::Read, 0)
    }

    fn body_read(&mut self, bytes_read: i32) -> ReadPlan {
        if bytes_read == ERR_IO_PENDING {
            return self.plan(ReadAction::Pending, 0);
        }
        if bytes_read <= 0 {
            return self.plan(ReadAction::Finish, bytes_read);
        }
        let read = i64::from(self.read) + i64::from(bytes_read);
        if read > MAX_MESSAGE as i64 {
            return self.plan(ReadAction::Finish, ERR_DNS_MALFORMED_RESPONSE);
        }
        self.read = read as i32;
        assert!(self.read <= self.capacity);
        if self.read == self.capacity {
            self.capacity += GROWTH;
        }
        self.plan(ReadAction::Read, 0)
    }

    fn body_size(&self) -> usize {
        usize::try_from(self.read).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_limit_is_valid_and_extra_octet_is_rejected() {
        let mut body = new_body();
        let initial = body.headers(0, false, 200, b"application/dns-message", false, 0);
        assert_eq!(initial.capacity, 65_536);
        assert_eq!(body.body_read(65_535).action, ReadAction::Read);
        assert_eq!(body.body_read(0).error, 0);
        assert_eq!(body.body_size(), 65_535);
        assert_eq!(body.body_read(1).error, ERR_DNS_MALFORMED_RESPONSE);
    }

    #[test]
    fn content_length_is_initial_capacity_and_transport_errors_propagate() {
        let mut body = new_body();
        assert_eq!(
            body.headers(-105, true, 0, b"", false, 0).error,
            ERR_DNS_SECURE_RESOLVER_HOSTNAME_RESOLUTION_FAILED
        );
        assert_eq!(body.headers(0, false, 200, b"application/dns-message", true, 2).capacity, 3);
        assert_eq!(body.body_read(3).capacity, 16_387);
        assert_eq!(body.body_read(ERR_IO_PENDING).action, ReadAction::Pending);
        assert_eq!(body.body_read(0).action, ReadAction::Finish);
    }
}
