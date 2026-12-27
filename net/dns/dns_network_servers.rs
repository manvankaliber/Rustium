// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::dns_server_state")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum UpgradeStatus {
        Unused,
        Success,
        SuccessAfterFailure,
        Failure,
        FailureAfterSuccess,
    }

    struct Server {
        eligible: bool,
        failures: i32,
        failed_at: i64,
    }

    extern "Rust" {
        type Health;
        fn new_health() -> Box<Health>;
        fn failure(self: &mut Health, now: i64);
        fn success(self: &mut Health, now: i64);
        fn failures(self: &Health) -> i32;
        fn seen_success(self: &Health) -> bool;
        fn available(self: &Health, limit: i32) -> bool;
        fn observe(self: &Health, eligible: bool) -> Server;
        fn upgrade_status(self: &Health, limit: i32) -> UpgradeStatus;

        type Attempts;
        fn new_attempts(
            servers: usize,
            first: usize,
            max_attempts: i32,
            max_failures: i32,
        ) -> Box<Attempts>;
        fn server_count(self: &Attempts) -> usize;
        fn can_attempt(self: &Attempts, servers: &[Server]) -> bool;
        fn take(self: &mut Attempts, servers: &[Server]) -> usize;
    }
}

use ffi::{Server, UpgradeStatus};

#[derive(Default)]
struct Health {
    failures: i32,
    seen_success: bool,
    seen_failure: bool,
    failed_at: i64,
    succeeded_at: i64,
}

fn new_health() -> Box<Health> {
    Box::default()
}

impl Health {
    fn failure(&mut self, now: i64) {
        self.failures = self.failures.saturating_add(1);
        self.failed_at = now;
        self.seen_failure = true;
    }

    fn success(&mut self, now: i64) {
        self.failures = 0;
        self.seen_success = true;
        self.failed_at = 0;
        self.succeeded_at = now;
    }

    fn failures(&self) -> i32 {
        self.failures
    }
    fn seen_success(&self) -> bool {
        self.seen_success
    }
    fn available(&self, limit: i32) -> bool {
        self.failures < limit && self.seen_success
    }

    fn observe(&self, eligible: bool) -> Server {
        Server { eligible, failures: self.failures, failed_at: self.failed_at }
    }

    fn upgrade_status(&self, limit: i32) -> UpgradeStatus {
        if self.available(limit) {
            if self.seen_failure {
                UpgradeStatus::SuccessAfterFailure
            } else {
                UpgradeStatus::Success
            }
        } else if self.succeeded_at != 0 {
            UpgradeStatus::FailureAfterSuccess
        } else if self.failed_at != 0 {
            UpgradeStatus::Failure
        } else {
            UpgradeStatus::Unused
        }
    }
}

struct Attempts {
    returned: Vec<i32>,
    next: usize,
    max_attempts: i32,
    max_failures: i32,
}

fn new_attempts(
    servers: usize,
    first: usize,
    max_attempts: i32,
    max_failures: i32,
) -> Box<Attempts> {
    Box::new(Attempts { returned: vec![0; servers], next: first, max_attempts, max_failures })
}

impl Attempts {
    fn server_count(&self) -> usize {
        self.returned.len()
    }

    fn can_attempt(&self, servers: &[Server]) -> bool {
        assert_eq!(servers.len(), self.returned.len());
        self.returned
            .iter()
            .zip(servers)
            .any(|(&attempts, server)| attempts < self.max_attempts && server.eligible)
    }

    fn take(&mut self, servers: &[Server]) -> usize {
        assert_eq!(servers.len(), self.returned.len());
        let mut oldest: Option<(usize, i64)> = None;
        for _ in 0..servers.len() {
            let index = self.next;
            self.next = (index + 1) % servers.len();
            let server = &servers[index];
            if self.returned[index] >= self.max_attempts || !server.eligible {
                continue;
            }
            if server.failures < self.max_failures {
                self.returned[index] += 1;
                return index;
            }
            if oldest.is_none_or(|(_, failed_at)| server.failed_at < failed_at) {
                oldest = Some((index, server.failed_at));
            }
        }
        let (index, _) = oldest.expect("no eligible DNS server");
        self.returned[index] += 1;
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fallback_preserves_rotation_and_skips_unavailable_servers() {
        let mut attempts = new_attempts(3, 1, 2, 1);
        let mut servers = [
            Server { eligible: true, failures: 1, failed_at: 20 },
            Server { eligible: false, failures: 0, failed_at: 0 },
            Server { eligible: true, failures: 1, failed_at: 10 },
        ];
        assert_eq!(attempts.take(&servers), 2);
        servers[0].failures = 0;
        assert_eq!(attempts.take(&servers), 0);
        assert_eq!(attempts.take(&servers), 0);
        assert_eq!(attempts.take(&servers), 2);
        assert!(!attempts.can_attempt(&servers));
    }

    #[test]
    fn recovery_retains_previous_failures_for_upgrade_metrics() {
        let mut health = new_health();
        assert_eq!(health.upgrade_status(2), UpgradeStatus::Unused);
        health.failure(5);
        assert_eq!(health.upgrade_status(2), UpgradeStatus::Failure);
        health.success(6);
        assert_eq!(health.upgrade_status(2), UpgradeStatus::SuccessAfterFailure);
        health.failure(8);
        assert!(health.available(2));
        health.failure(9);
        assert_eq!(health.upgrade_status(2), UpgradeStatus::FailureAfterSuccess);
    }
}
