// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::{BTreeSet, HashSet};

#[cxx::bridge(namespace = "net::quic_pool_state")]
mod ffi {
    struct Families {
        first_ipv6: bool,
        fallback: bool,
    }
    struct ResultCode {
        present: bool,
        value: i32,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum SocketAction {
        Tag,
        ReceiveBuffer,
        Fragment,
        ReceiveEcn,
        SendBuffer,
        Finish,
        Error,
    }
    struct SocketConfig {
        step: u8,
    }
    struct MigrationOptions {
        port: bool,
        network: bool,
        early: bool,
        retry: bool,
        idle: bool,
    }
    extern "Rust" {
        type Race;
        fn new_race() -> Box<Race>;
        fn families(self: &Race, secondary: bool, primary: bool, resolved: bool) -> Families;
        fn claim(self: &mut Race, key: &[u8]) -> bool;
        fn failed_family(self: &mut Race, ipv6: bool);
        fn can_arm(self: &Race, secondary: bool, primary_in_flight: bool) -> bool;
        fn arm(self: &mut Race, delay: i64, elapsed: i64) -> i64;

        type DnsJob;
        fn new_dns_job() -> Box<DnsJob>;
        fn resolved(self: &DnsJob) -> bool;
        fn finish_dns(self: &mut DnsJob);
        fn report_failure(self: &mut DnsJob, error: i32) -> bool;
        fn take_failure(self: &mut DnsJob) -> ResultCode;

        type Connector;
        fn new_connector() -> Box<Connector>;
        fn start_attempt(self: &mut Connector);
        fn attempts_started(self: &Connector) -> usize;
        fn in_flight(self: &Connector) -> bool;
        fn mark_pending(self: &mut Connector);
        fn finish_attempt(self: &mut Connector);
        fn set_last_error(self: &mut Connector, error: i32);
        fn last_error(self: &Connector) -> ResultCode;

        type AttemptGroup;
        fn new_attempt_group() -> Box<AttemptGroup>;
        fn add_request(self: &mut AttemptGroup, id: usize) -> bool;
        fn remove_request(self: &mut AttemptGroup, id: usize) -> bool;
        fn has_request(self: &AttemptGroup, id: usize) -> bool;
        fn has_requests(self: &AttemptGroup) -> bool;
        fn begin_notifications(self: &mut AttemptGroup);
        fn take_next_request(self: &mut AttemptGroup) -> usize;
        fn should_drop(self: &AttemptGroup) -> bool;
        fn should_wait_for_attempts(result: i32, remaining: usize) -> bool;

        type Attempt;
        fn new_attempt() -> Box<Attempt>;
        fn attempt_phase(self: &Attempt) -> u8;
        fn set_attempt_phase(self: &mut Attempt, phase: u8);
        fn take_attempt_phase(self: &mut Attempt) -> u8;
        fn continue_attempt(self: &Attempt, rv: i32) -> bool;
        fn session_created(self: &Attempt) -> bool;
        fn finish_session_creation(self: &mut Attempt);
        fn retried(self: &Attempt) -> bool;
        fn record_retry(self: &mut Attempt, found_alternate: bool);
        fn should_search_alternate(
            enabled: bool,
            confirmed: bool,
            on_default: bool,
            retryable_error: bool,
        ) -> bool;

        type Job;
        fn new_job(phase: u8) -> Box<Job>;
        fn job_phase(self: &Job) -> u8;
        fn set_job_phase(self: &mut Job, phase: u8);
        fn take_job_phase(self: &mut Job) -> u8;
        fn continue_job(self: &Job, rv: i32) -> bool;
        fn next_on_success(self: &mut Job, rv: i32, phase: u8) -> i32;

        fn new_socket_config() -> SocketConfig;
        fn socket_step(config: &mut SocketConfig, result: i32) -> SocketAction;
        fn socket_error_step(config: &SocketConfig) -> u8;
        fn migration_options(
            network_supported: bool,
            port: bool,
            network: bool,
            early: bool,
            retry: bool,
            idle: bool,
        ) -> MigrationOptions;
        fn select_network(networks: &[i64], current: i64, invalid: i64) -> i64;
        fn select_version(
            alpns: &CxxVector<CxxString>,
            supported: &CxxVector<CxxString>,
            known: &[u8],
            has_known: bool,
            optional: bool,
        ) -> usize;
    }
}

fn new_socket_config() -> ffi::SocketConfig {
    ffi::SocketConfig { step: 0 }
}

fn socket_step(config: &mut ffi::SocketConfig, result: i32) -> ffi::SocketAction {
    use ffi::SocketAction;
    // Step 0 observes Connect, step 1 follows tag application, followed by
    // receive buffer, fragmentation, ECN, then the optional send buffer.
    if result != 0 && !(config.step == 3 && result == crate::errors::ERR_NOT_IMPLEMENTED) {
        return SocketAction::Error;
    }
    let action = match config.step {
        0 => SocketAction::Tag,
        1 => SocketAction::ReceiveBuffer,
        2 => SocketAction::Fragment,
        3 => SocketAction::ReceiveEcn,
        4 => SocketAction::SendBuffer,
        _ => return SocketAction::Finish,
    };
    config.step += 1;
    action
}
fn socket_error_step(config: &ffi::SocketConfig) -> u8 {
    // The socket tag has no result. Collapse that action in the public UMA
    // enum used to report the failing operation.
    config.step.saturating_sub(1)
}

fn migration_options(
    network_supported: bool,
    port: bool,
    network: bool,
    early: bool,
    retry: bool,
    idle: bool,
) -> ffi::MigrationOptions {
    let network = network_supported && network;
    let early = network && early;
    ffi::MigrationOptions {
        port,
        network,
        early,
        retry: early && retry,
        idle: idle && (port || early),
    }
}

pub struct Race {
    preferred_ipv6: bool,
    slow_timer_started: bool,
    claimed: HashSet<Vec<u8>>,
}
fn new_race() -> Box<Race> {
    Box::new(Race { preferred_ipv6: true, slow_timer_started: false, claimed: HashSet::new() })
}
impl Race {
    fn families(&self, secondary: bool, primary: bool, resolved: bool) -> ffi::Families {
        ffi::Families {
            first_ipv6: if secondary { primary } else { self.preferred_ipv6 },
            fallback: !secondary || resolved,
        }
    }
    fn claim(&mut self, key: &[u8]) -> bool {
        if self.claimed.contains(key) {
            return false;
        }
        self.claimed.insert(key.to_vec())
    }
    fn failed_family(&mut self, ipv6: bool) {
        self.preferred_ipv6 = !ipv6;
    }
    fn can_arm(&self, secondary: bool, primary_in_flight: bool) -> bool {
        !self.slow_timer_started && !secondary && primary_in_flight
    }
    fn arm(&mut self, delay: i64, elapsed: i64) -> i64 {
        if delay <= 0 {
            return -1;
        }
        self.slow_timer_started = true;
        if elapsed == i64::MAX || elapsed == i64::MIN {
            return if elapsed == i64::MAX { 0 } else { i64::MAX };
        }
        delay.saturating_sub(elapsed).max(0)
    }
}

pub struct DnsJob {
    resolved: bool,
    report: Option<i32>,
}
fn new_dns_job() -> Box<DnsJob> {
    Box::new(DnsJob { resolved: false, report: None })
}
impl DnsJob {
    fn resolved(&self) -> bool {
        self.resolved
    }
    fn finish_dns(&mut self) {
        self.resolved = true;
    }
    fn report_failure(&mut self, error: i32) -> bool {
        self.report.replace(error).is_none()
    }
    fn take_failure(&mut self) -> ffi::ResultCode {
        result_code(self.report.take())
    }
}

pub struct Connector {
    started: usize,
    active: bool,
    failure: Option<i32>,
}
fn new_connector() -> Box<Connector> {
    Box::new(Connector { started: 0, active: false, failure: None })
}
impl Connector {
    fn start_attempt(&mut self) {
        self.started = self.started.wrapping_add(1);
    }
    fn attempts_started(&self) -> usize {
        self.started
    }
    fn in_flight(&self) -> bool {
        self.active
    }
    fn mark_pending(&mut self) {
        self.active = true;
    }
    fn finish_attempt(&mut self) {
        self.active = false;
    }
    fn set_last_error(&mut self, error: i32) {
        self.failure = Some(error);
    }
    fn last_error(&self) -> ffi::ResultCode {
        result_code(self.failure)
    }
}
fn result_code(code: Option<i32>) -> ffi::ResultCode {
    ffi::ResultCode { present: code.is_some(), value: code.unwrap_or(0) }
}

pub struct AttemptGroup {
    requests: BTreeSet<usize>,
    notifying: bool,
}
fn new_attempt_group() -> Box<AttemptGroup> {
    Box::new(AttemptGroup { requests: BTreeSet::new(), notifying: false })
}
impl AttemptGroup {
    fn add_request(&mut self, id: usize) -> bool {
        self.requests.insert(id)
    }
    fn remove_request(&mut self, id: usize) -> bool {
        self.requests.remove(&id)
    }
    fn has_request(&self, id: usize) -> bool {
        self.requests.contains(&id)
    }
    fn has_requests(&self) -> bool {
        !self.requests.is_empty()
    }
    fn begin_notifications(&mut self) {
        self.notifying = true;
    }
    fn take_next_request(&mut self) -> usize {
        self.requests.pop_first().unwrap_or(0)
    }
    fn should_drop(&self) -> bool {
        !self.notifying && self.requests.is_empty()
    }
}
fn should_wait_for_attempts(result: i32, remaining: usize) -> bool {
    result != 0 && remaining != 0
}

pub struct Attempt {
    phase: u8,
    created: bool,
    retried: bool,
}
fn new_attempt() -> Box<Attempt> {
    Box::new(Attempt { phase: 0, created: false, retried: false })
}
impl Attempt {
    fn attempt_phase(&self) -> u8 {
        self.phase
    }
    fn set_attempt_phase(&mut self, phase: u8) {
        self.phase = phase;
    }
    fn take_attempt_phase(&mut self) -> u8 {
        std::mem::take(&mut self.phase)
    }
    fn continue_attempt(&self, rv: i32) -> bool {
        self.phase != 0 && rv != crate::errors::ERR_IO_PENDING
    }
    fn session_created(&self) -> bool {
        self.created
    }
    fn finish_session_creation(&mut self) {
        self.created = true;
    }
    fn retried(&self) -> bool {
        self.retried
    }
    fn record_retry(&mut self, found_alternate: bool) {
        self.retried = found_alternate;
    }
}
fn should_search_alternate(
    enabled: bool,
    confirmed: bool,
    on_default: bool,
    retryable_error: bool,
) -> bool {
    enabled && !confirmed && on_default && retryable_error
}

pub struct Job(u8);
fn new_job(phase: u8) -> Box<Job> {
    Box::new(Job(phase))
}
impl Job {
    fn job_phase(&self) -> u8 {
        self.0
    }
    fn set_job_phase(&mut self, phase: u8) {
        self.0 = phase;
    }
    fn take_job_phase(&mut self) -> u8 {
        std::mem::take(&mut self.0)
    }
    fn continue_job(&self, rv: i32) -> bool {
        self.0 != 0 && rv != crate::errors::ERR_IO_PENDING
    }
    fn next_on_success(&mut self, rv: i32, phase: u8) -> i32 {
        if rv == 0 {
            self.0 = phase;
        }
        rv
    }
}

fn select_network(networks: &[i64], current: i64, invalid: i64) -> i64 {
    networks.iter().copied().find(|&network| network != current).unwrap_or(invalid)
}

// Return one of the supported-version indices, or a sentinel for the known
// Alt-Svc version / no configuration. Preserve resolver ALPN preference.
fn select_version(
    alpns: &cxx::CxxVector<cxx::CxxString>,
    supported: &cxx::CxxVector<cxx::CxxString>,
    known: &[u8],
    has_known: bool,
    optional: bool,
) -> usize {
    if alpns.is_empty() {
        return if optional { usize::MAX - 1 } else { usize::MAX };
    }
    if has_known {
        return if alpns.iter().any(|alpn| alpn.as_bytes() == known) {
            usize::MAX - 1
        } else {
            usize::MAX
        };
    }
    for alpn in alpns {
        if let Some(index) = supported.iter().position(|v| v.as_bytes() == alpn.as_bytes()) {
            return index;
        }
    }
    usize::MAX
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn socket_sequence_and_error_steps() {
        use ffi::SocketAction as A;
        let mut cfg = new_socket_config();
        assert_eq!(socket_step(&mut cfg, 0), A::Tag);
        assert_eq!(socket_step(&mut cfg, 0), A::ReceiveBuffer);
        assert_eq!(socket_step(&mut cfg, 0), A::Fragment);
        assert_eq!(socket_step(&mut cfg, crate::errors::ERR_NOT_IMPLEMENTED), A::ReceiveEcn);
        assert_eq!(socket_step(&mut cfg, 0), A::SendBuffer);
        assert_eq!(socket_step(&mut cfg, 0), A::Finish);
        let mut cfg = new_socket_config();
        assert_eq!(socket_step(&mut cfg, -10), A::Error);
        assert_eq!(socket_error_step(&cfg), 0);
        let mut job = new_job(1);
        assert_eq!(job.take_job_phase(),1);
        assert_eq!(job.next_on_success(-1,2),-1);
        assert_eq!(job.job_phase(),0);
        assert_eq!(job.next_on_success(0,2),0);
        assert!(job.continue_job(0));
        assert_eq!(job.take_job_phase(),2);
    }
    #[test]
    fn families_alternate_then_split_until_dns_finishes() {
        let mut race = new_race();
        assert!(race.families(false, true, false).first_ipv6);
        race.failed_family(true);
        assert!(!race.families(false, true, false).first_ipv6);
        assert!(race.families(true, true, false).first_ipv6);
        assert!(!race.families(true, false, false).fallback);
        assert!(race.families(true, false, true).fallback);
        assert!(race.claim(b"first"));
        assert!(!race.claim(b"first"));
        assert_eq!(race.arm(10, 11), 0);
        assert!(!race.can_arm(false, true));
    }
    #[test]
    fn pending_failure_notification_carries_most_recent_error() {
        let mut job = new_dns_job();
        assert!(job.report_failure(-1));
        assert!(!job.report_failure(-2));
        assert_eq!(job.take_failure().value, -2);
        assert!(!job.take_failure().present);
    }
}
