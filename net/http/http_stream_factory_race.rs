// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! The main TCP job's wait protocol. Each operation commits its state before
//! returning a decision. Native task posting and callbacks happen afterward.

#[allow(dead_code)]
#[path = "../base/net_error_rust_ids.rs"]
mod errors;

use ffi::{JobRole, QuicFailure, StartOrder, WaitAction};

#[cxx::bridge(namespace = "net::stream_factory")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    #[repr(u8)]
    enum JobRole {
        Main,
        Alternative,
        Dns,
        WebSocket,
    }

    #[derive(Debug, PartialEq, Eq)]
    #[repr(u8)]
    enum WaitAction {
        None,
        Block,
        Post,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum JobCompletion {
        Pending,
        Preconnect,
        Certificate,
        ClientAuth,
        Failed,
        MissingBidirectional,
        WebSocket,
        Bidirectional,
        Stream,
    }

    struct QuicFailure {
        log_failure: bool,
        record_remaining: bool,
        resume: WaitAction,
    }

    struct StartOrder {
        first: JobRole,
        second: JobRole,
        third: JobRole,
        fourth: JobRole,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum CandidatePrune {
        KeepAll,
        KeepDns,
        DropDns,
    }

    struct OrphanPlan {
        cancel_main: bool,
        orphan_alternative: bool,
        orphan_dns: bool,
        cancel_websocket: bool,
    }

    struct JobResult {
        error: i32,
        failed_on_default_network: bool,
    }

    extern "Rust" {
        type MainJobRace;

        fn new_main_job_race(delay_with_spdy: bool) -> Box<MainJobRace>;
        fn job_completion(
            result: i32,
            preconnect: bool,
            certificate: bool,
            websocket: bool,
            bidirectional: bool,
            has_bidirectional: bool,
        ) -> JobCompletion;
        fn start_order() -> StartOrder;
        fn prune_candidates(reusable_dns: bool, reusable_or_duplicate_alt: bool) -> CandidatePrune;
        fn preconnect_uses_backup(result: i32, has_backup: bool) -> bool;
        fn begin(
            self: &mut MainJobRace,
            alternative: bool,
            dns: bool,
            websocket: bool,
            reusable_tcp: bool,
        );
        fn orphan_plan(
            self: &MainJobRace,
            winner: JobRole,
            alternative: bool,
            dns: bool,
        ) -> OrphanPlan;
        fn result(self: &MainJobRace, role: JobRole) -> JobResult;
        fn set_error(self: &mut MainJobRace, role: JobRole, error: i32);
        fn failed_on_default_network(self: &mut MainJobRace, role: JobRole);
        fn reset_results(self: &mut MainJobRace);
        fn blocked(self: &MainJobRace) -> bool;
        fn resumed(self: &MainJobRace) -> bool;
        fn delay_us(self: &MainJobRace) -> i64;
        fn set_delay(self: &mut MainJobRace, proposed_us: i64, spdy_available: bool) -> i64;
        fn wait(self: &MainJobRace, role: JobRole) -> WaitAction;
        fn unblock(
            self: &mut MainJobRace,
            role: JobRole,
            alternative: bool,
            has_main: bool,
            main_waiting: bool,
            immediate: bool,
        ) -> WaitAction;
        fn initialized(
            self: &mut MainJobRace,
            role: JobRole,
            alternative: bool,
            has_main: bool,
            main_waiting: bool,
            result: i32,
            fast_fail: bool,
        ) -> WaitAction;
        fn quic_attempt_failed(
            self: &mut MainJobRace,
            role: JobRole,
            alternative: bool,
            has_main: bool,
            main_waiting: bool,
            orphaned: bool,
            fast_fail: bool,
        ) -> QuicFailure;
        fn take_resume(self: &mut MainJobRace) -> bool;
        fn finish_resume(self: &mut MainJobRace);
        fn reset_for_proxy_retry(self: &mut MainJobRace);
    }
}

const MAX_DELAY_US: i64 = 3_000_000;

#[derive(Default)]
struct ResultState {
    error: i32,
    failed_on_default_network: bool,
}

struct MainJobRace {
    main: ResultState,
    alternative: ResultState,
    dns: ResultState,
    blocked: bool,
    resumed: bool,
    delay_us: i64,
    delay_with_spdy: bool,
    initialization_failed: bool,
    remaining_recorded: bool,
}

fn new_main_job_race(delay_with_spdy: bool) -> Box<MainJobRace> {
    Box::new(MainJobRace {
        main: ResultState::default(),
        alternative: ResultState::default(),
        dns: ResultState::default(),
        blocked: false,
        resumed: false,
        delay_us: 0,
        delay_with_spdy,
        initialization_failed: false,
        remaining_recorded: false,
    })
}

fn job_completion(
    result: i32,
    preconnect: bool,
    certificate: bool,
    websocket: bool,
    bidirectional: bool,
    has_bidirectional: bool,
) -> ffi::JobCompletion {
    if result == errors::ERR_IO_PENDING {
        ffi::JobCompletion::Pending
    } else if preconnect {
        ffi::JobCompletion::Preconnect
    } else if certificate {
        ffi::JobCompletion::Certificate
    } else if result == errors::ERR_SSL_CLIENT_AUTH_CERT_NEEDED {
        ffi::JobCompletion::ClientAuth
    } else if result != 0 {
        ffi::JobCompletion::Failed
    } else if websocket {
        ffi::JobCompletion::WebSocket
    } else if bidirectional {
        if has_bidirectional {
            ffi::JobCompletion::Bidirectional
        } else {
            ffi::JobCompletion::MissingBidirectional
        }
    } else {
        ffi::JobCompletion::Stream
    }
}

fn start_order() -> StartOrder {
    StartOrder {
        first: JobRole::Alternative,
        second: JobRole::Dns,
        third: JobRole::WebSocket,
        fourth: JobRole::Main,
    }
}

fn prune_candidates(reusable_dns: bool, reusable_or_duplicate_alt: bool) -> ffi::CandidatePrune {
    if reusable_dns {
        ffi::CandidatePrune::KeepDns
    } else if reusable_or_duplicate_alt {
        ffi::CandidatePrune::DropDns
    } else {
        ffi::CandidatePrune::KeepAll
    }
}

fn preconnect_uses_backup(result: i32, has_backup: bool) -> bool {
    has_backup && result == errors::ERR_DNS_NO_MATCHING_SUPPORTED_ALPN
}

fn gates_main(role: JobRole, alternative: bool) -> bool {
    role == JobRole::Alternative || (role == JobRole::Dns && !alternative)
}

impl MainJobRace {
    fn begin(&mut self, alternative: bool, dns: bool, websocket: bool, reusable_tcp: bool) {
        self.blocked |= alternative || websocket || (dns && !reusable_tcp);
    }

    fn orphan_plan(&self, winner: JobRole, alternative: bool, dns: bool) -> ffi::OrphanPlan {
        // Keep the main job as evidence for brokenness if the H3 winner used
        // a different network, or if the other H3 candidate can still fail.
        let cancel_main = match winner {
            JobRole::Alternative => !self.alternative.failed_on_default_network && !dns,
            JobRole::Dns => !self.dns.failed_on_default_network && !alternative,
            JobRole::WebSocket => true,
            _ => false,
        };
        ffi::OrphanPlan {
            cancel_main,
            orphan_alternative: alternative && (winner == JobRole::Main || winner == JobRole::Dns),
            orphan_dns: dns && (winner == JobRole::Main || winner == JobRole::Alternative),
            cancel_websocket: winner == JobRole::Main,
        }
    }

    fn result_mut(&mut self, role: JobRole) -> &mut ResultState {
        match role {
            JobRole::Main => &mut self.main,
            JobRole::Alternative => &mut self.alternative,
            JobRole::Dns => &mut self.dns,
            _ => unreachable!("WebSocket H3 does not participate in brokenness reporting"),
        }
    }

    fn result(&self, role: JobRole) -> ffi::JobResult {
        let state = match role {
            JobRole::Main => &self.main,
            JobRole::Alternative => &self.alternative,
            JobRole::Dns => &self.dns,
            _ => unreachable!("WebSocket H3 does not participate in brokenness reporting"),
        };
        ffi::JobResult {
            error: state.error,
            failed_on_default_network: state.failed_on_default_network,
        }
    }

    fn set_error(&mut self, role: JobRole, error: i32) {
        self.result_mut(role).error = error;
    }

    fn failed_on_default_network(&mut self, role: JobRole) {
        self.result_mut(role).failed_on_default_network = true;
    }

    fn reset_results(&mut self) {
        self.main = ResultState::default();
        self.alternative = ResultState::default();
        self.dns = ResultState::default();
    }

    fn blocked(&self) -> bool {
        self.blocked
    }

    fn resumed(&self) -> bool {
        self.resumed
    }

    fn delay_us(&self) -> i64 {
        self.delay_us
    }

    fn set_delay(&mut self, proposed_us: i64, spdy_available: bool) -> i64 {
        if self.blocked {
            self.delay_us = if spdy_available && !self.delay_with_spdy {
                0
            } else {
                proposed_us.min(MAX_DELAY_US)
            };
        }
        self.delay_us
    }

    fn wait(&self, role: JobRole) -> WaitAction {
        if role != JobRole::Main {
            WaitAction::None
        } else if self.blocked {
            WaitAction::Block
        } else if self.delay_us != 0 {
            WaitAction::Post
        } else {
            WaitAction::None
        }
    }

    fn unblock(
        &mut self,
        role: JobRole,
        alternative: bool,
        has_main: bool,
        main_waiting: bool,
        immediate: bool,
    ) -> WaitAction {
        if role == JobRole::Main || (role == JobRole::Dns && alternative) || !has_main {
            return WaitAction::None;
        }
        self.blocked = false;
        if immediate {
            self.delay_us = 0;
        }
        // If TCP has not reached WAIT, its eventual wait decision posts the
        // timer. If it has passed WAIT, it needs no timer.
        if main_waiting {
            WaitAction::Post
        } else {
            WaitAction::None
        }
    }

    fn initialized(
        &mut self,
        role: JobRole,
        alternative: bool,
        has_main: bool,
        main_waiting: bool,
        result: i32,
        fast_fail: bool,
    ) -> WaitAction {
        if result == 0 {
            return WaitAction::None;
        }
        let failed = gates_main(role, alternative) && result != errors::ERR_IO_PENDING;
        self.initialization_failed |= failed;
        let immediate =
            failed && (fast_fail || result == errors::ERR_DNS_NO_MATCHING_SUPPORTED_ALPN);
        self.unblock(role, alternative, has_main, main_waiting, immediate)
    }

    fn quic_attempt_failed(
        &mut self,
        role: JobRole,
        alternative: bool,
        has_main: bool,
        main_waiting: bool,
        orphaned: bool,
        fast_fail: bool,
    ) -> QuicFailure {
        if !gates_main(role, alternative)
            || self.initialization_failed
            || !has_main
            || self.blocked
            || self.resumed
            || self.delay_us == 0
        {
            return QuicFailure {
                log_failure: false,
                record_remaining: false,
                resume: WaitAction::None,
            };
        }

        let record_remaining = !self.remaining_recorded && !orphaned;
        self.remaining_recorded |= record_remaining;
        let resume = if fast_fail {
            self.unblock(role, alternative, has_main, main_waiting, true)
        } else {
            WaitAction::None
        };
        QuicFailure { log_failure: true, record_remaining, resume }
    }

    fn take_resume(&mut self) -> bool {
        !std::mem::replace(&mut self.resumed, true)
    }

    fn finish_resume(&mut self) {
        self.delay_us = 0;
    }

    fn reset_for_proxy_retry(&mut self) {
        self.blocked = false;
        self.resumed = false;
        self.initialization_failed = false;
        self.remaining_recorded = false;
        // The native controller cancels its task. The original controller
        // retains the negotiated delay across proxy fallback.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use errors::{ERR_DNS_NO_MATCHING_SUPPORTED_ALPN, ERR_FAILED, ERR_IO_PENDING};

    #[test]
    fn reusable_dns_takes_priority_over_the_advertised_candidate() {
        assert_eq!(prune_candidates(true, true), ffi::CandidatePrune::KeepDns);
        assert_eq!(prune_candidates(true, false), ffi::CandidatePrune::KeepDns);
        assert_eq!(prune_candidates(false, true), ffi::CandidatePrune::DropDns);
        assert_eq!(prune_candidates(false, false), ffi::CandidatePrune::KeepAll);
    }

    #[test]
    fn preconnect_uses_tcp_backup_only_when_dns_has_no_matching_alpn() {
        assert!(preconnect_uses_backup(ERR_DNS_NO_MATCHING_SUPPORTED_ALPN, true));
        assert!(!preconnect_uses_backup(ERR_DNS_NO_MATCHING_SUPPORTED_ALPN, false));
        assert!(!preconnect_uses_backup(ERR_FAILED, true));
        assert!(!preconnect_uses_backup(0, true));
    }

    #[test]
    fn classifies_completion_in_callback_priority_order() {
        let client_auth = errors::ERR_SSL_CLIENT_AUTH_CERT_NEEDED;
        assert_eq!(job_completion(ERR_IO_PENDING, true, true, true, true, true), ffi::JobCompletion::Pending);
        assert_eq!(job_completion(client_auth, true, true, false, false, false), ffi::JobCompletion::Preconnect);
        assert_eq!(job_completion(ERR_FAILED, false, true, false, false, false), ffi::JobCompletion::Certificate);
        assert_eq!(job_completion(client_auth, false, false, false, false, false), ffi::JobCompletion::ClientAuth);
        assert_eq!(job_completion(ERR_FAILED, false, false, true, true, true), ffi::JobCompletion::Failed);
        assert_eq!(job_completion(0, false, false, true, true, true), ffi::JobCompletion::WebSocket);
        assert_eq!(job_completion(0, false, false, false, true, true), ffi::JobCompletion::Bidirectional);
        assert_eq!(job_completion(0, false, false, false, true, false), ffi::JobCompletion::MissingBidirectional);
        assert_eq!(job_completion(0, false, false, false, false, false), ffi::JobCompletion::Stream);
    }

    #[test]
    fn checks_order_and_dns_reuse_exemption() {
        let order = start_order();
        assert_eq!([order.first, order.second, order.third, order.fourth],
                   [JobRole::Alternative, JobRole::Dns, JobRole::WebSocket, JobRole::Main]);

        let mut race = new_main_job_race(false);
        race.begin(false, true, false, true);
        assert_eq!(race.wait(JobRole::Main), WaitAction::None);
        race.begin(true, true, false, true);
        assert_eq!(race.wait(JobRole::Main), WaitAction::Block);
        assert_eq!(race.wait(JobRole::Dns), WaitAction::None);
        assert_eq!(race.wait(JobRole::WebSocket), WaitAction::None);
    }

    #[test]
    fn schedules_only_after_the_main_job_enters_wait() {
        let mut race = new_main_job_race(true);
        race.begin(false, true, false, false);
        assert_eq!(race.set_delay(4_000_000, true), MAX_DELAY_US);
        assert_eq!(race.initialized(JobRole::Dns, false, true, false, ERR_IO_PENDING, false), WaitAction::None);
        assert_eq!(race.wait(JobRole::Main), WaitAction::Post);
        assert_eq!(race.delay_us(), MAX_DELAY_US);
        assert!(race.take_resume());
        assert!(!race.take_resume());
        race.finish_resume();
        assert_eq!(race.delay_us(), 0);
    }

    #[test]
    fn alternative_gates_over_dns_and_spdy_reuse_suppresses_delay() {
        let mut race = new_main_job_race(false);
        race.begin(true, true, false, false);
        assert_eq!(race.set_delay(200, true), 0);
        assert_eq!(race.initialized(JobRole::Dns, true, true, true, ERR_FAILED, true), WaitAction::None);
        assert_eq!(race.wait(JobRole::Main), WaitAction::Block);
        assert_eq!(race.initialized(JobRole::Alternative, true, true, true, ERR_IO_PENDING, false), WaitAction::Post);
        assert_eq!(race.delay_us(), 0);
    }

    #[test]
    fn initialization_alpn_error_cancels_wait_in_both_feature_arms() {
        for fast_fail in [false, true] {
            let mut race = new_main_job_race(false);
            race.begin(false, true, false, false);
            race.set_delay(42, false);
            assert_eq!(race.initialized(JobRole::Dns, false, true, true,
                                        ERR_DNS_NO_MATCHING_SUPPORTED_ALPN, fast_fail), WaitAction::Post);
            assert_eq!(race.delay_us(), 0);
            let failure =
                race.quic_attempt_failed(JobRole::Dns, false, true, true, false, fast_fail);
            assert!(!failure.log_failure);
        }
    }

    #[test]
    fn attempt_failures_report_once_and_fast_fail_replaces_the_timer() {
        let mut race = new_main_job_race(false);
        race.begin(true, false, false, false);
        race.set_delay(42, false);
        race.initialized(JobRole::Alternative, true, true, true, ERR_IO_PENDING, false);
        let orphan = race.quic_attempt_failed(JobRole::Alternative, true, true, true, true, false);
        assert!(orphan.log_failure);
        assert!(!orphan.record_remaining);
        assert_eq!(orphan.resume, WaitAction::None);
        let first = race.quic_attempt_failed(JobRole::Alternative, true, true, true, false, false);
        assert!(first.log_failure);
        assert!(first.record_remaining);
        assert_eq!(first.resume, WaitAction::None);
        let replacement =
            race.quic_attempt_failed(JobRole::Alternative, true, true, true, false, true);
        assert!(replacement.log_failure);
        assert!(!replacement.record_remaining);
        assert_eq!(replacement.resume, WaitAction::Post);
        assert_eq!(race.delay_us(), 0);
    }

    #[test]
    fn retry_rearms_race_and_clears_brokenness_evidence() {
        let mut race = new_main_job_race(false);
        race.begin(true, false, false, false);
        race.set_delay(42, false);
        race.initialized(JobRole::Alternative, true, true, true, ERR_FAILED, false);
        race.set_error(JobRole::Alternative, ERR_FAILED);
        race.failed_on_default_network(JobRole::Alternative);
        assert!(!race.orphan_plan(JobRole::Alternative, true, false).cancel_main);
        assert!(race.take_resume());

        race.reset_results();
        race.reset_for_proxy_retry();
        assert!(!race.resumed());
        assert!(!race.blocked());
        assert_eq!(race.result(JobRole::Alternative).error, 0);
        assert!(race.orphan_plan(JobRole::Alternative, true, false).cancel_main);
        assert_eq!(race.delay_us(), 42);

        race.begin(false, true, false, false);
        race.initialized(JobRole::Dns, false, true, true, ERR_IO_PENDING, false);
        assert!(race.quic_attempt_failed(JobRole::Dns, false, true, true, false, false).record_remaining);
    }

    #[test]
    fn binding_preserves_other_h3_candidates_for_brokenness_reporting() {
        let race = new_main_job_race(false);
        let tcp = race.orphan_plan(JobRole::Main, true, true);
        assert!(tcp.orphan_alternative && tcp.orphan_dns && tcp.cancel_websocket);
        assert!(!tcp.cancel_main);
        let alt = race.orphan_plan(JobRole::Alternative, true, true);
        assert!(alt.orphan_dns && !alt.cancel_main);
        let dns = race.orphan_plan(JobRole::Dns, true, true);
        assert!(dns.orphan_alternative && !dns.cancel_main);
        assert!(race.orphan_plan(JobRole::WebSocket, false, false).cancel_main);
    }
}
