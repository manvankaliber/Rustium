// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! TCP / QUIC racing and admission for an HTTP stream pool destination.
//! State changes finish before the native owner calls a resolver, starts an
//! attempt, reports a result, or notifies a job that may delete the manager.

#[allow(dead_code)]
#[path = "../base/net_error_rust_ids.rs"]
mod errors;
mod http_pool_endpoints;
mod http_pool_jobs;
mod http_pool_queue;

use errors::{
    ERR_ABORTED, ERR_DNS_NO_MATCHING_SUPPORTED_ALPN, ERR_INTERNET_DISCONNECTED,
    ERR_NETWORK_CHANGED, ERR_SSL_CLIENT_AUTH_CERT_NEEDED,
};
use ffi::{AttemptState, Availability, Gate, QuicAction, Ready, TcpFailure, TcpState};

const OK: i32 = 0;

#[cxx::bridge(namespace = "net::stream_pool")]
mod ffi {
    // These values are also recorded by trace events and NetLog.
    #[derive(Debug, PartialEq, Eq)]
    enum Availability {
        Available = 0,
        Draining = 1,
        Failing = 2,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Gate {
        Attempt = 0,
        NoPendingJob = 1,
        TcpWaitingOnUdp = 2,
        ThrottledForSpdy = 3,
        ReachedGroupLimit = 4,
        ReachedPoolLimit = 5,
        TcpNotAllowed = 6,
        UdpSucceeded = 7,
        ShuttingDown = 8,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum TcpState {
        NotStarted,
        Attempting,
        SucceededAtLeastOnce,
        AllEndpointsFailed,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Ready {
        Start,
        Wait,
        Throttle,
        GroupLimit,
        Reclaim,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum QuicAction {
        CompleteLater,
        NotifySession,
        Fail,
        ResumeTcp,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum TcpFailure {
        Ignore,
        NeedClientAuth,
        Certificate,
        Retry,
    }

    // Only the methods below change this record. The native owner may read
    // individual fields for logs, debug assertions and provider calls.
    struct AttemptState {
        availability: Availability,
        tcp: TcpState,
        initial: u8,
        dns_finished: bool,
        blocked: bool,
        throttle_passed: bool,
        has_quic_result: bool,
        quic_result: i32,
        has_tcp_error: bool,
        tcp_error: i32,
        final_error: i32,
    }

    extern "Rust" {
        fn new_attempts(blocked: bool) -> Box<AttemptState>;
        fn gate_name(gate: Gate) -> &'static str;
        fn initial_name(initial: u8) -> &'static str;
        fn tcp_name(tcp: TcpState) -> &'static str;
        fn quic_error_brokenable(error: i32) -> bool;
        fn pool_limit(active: usize, soft_cap: usize, additional: usize, capped: bool) -> bool;
        fn enough_attempts(requests: usize, preconnect: usize, attempts: usize) -> bool;
        fn can_stall(gate: Gate) -> bool;
        fn ready_action(gate: Gate) -> Ready;
        fn can_fallback(has_v4: bool, slow_v4: bool, has_v6: bool, slow_v6: bool) -> bool;
        fn can_complete(requests: usize, preconnects: usize, slots: usize, quic: bool) -> bool;
        fn mark_dns_finished(self: &mut AttemptState);
        fn first_attempt(self: &mut AttemptState, quic: bool, known: bool, spdy: bool) -> u8;
        fn mark_tcp_started(self: &mut AttemptState);
        fn mark_tcp_success(self: &mut AttemptState);
        fn record_tcp_error(self: &mut AttemptState, error: i32);
        fn tcp_failure(self: &mut AttemptState, result: i32, certificate: bool) -> TcpFailure;
        fn no_endpoint(self: &mut AttemptState, slots: usize, quic_attempt: bool) -> bool;
        fn precheck(self: &AttemptState, tcp_allowed: bool, quic_allowed: bool) -> Gate;
        fn check_limits(
            self: &AttemptState,
            fast: usize,
            supports_spdy: bool,
            respect: bool,
            group_full: bool,
            pool_full: bool,
        ) -> Gate;
        fn throttle_elapsed(self: &mut AttemptState);
        fn allow_tcp(self: &mut AttemptState);
        fn start_delay(self: &AttemptState, running: bool, tcp_allowed: bool) -> bool;
        fn may_attempt_quic(self: &AttemptState, quic_allowed: bool) -> bool;
        fn finish_quic(self: &mut AttemptState, result: i32, overwrite: bool) -> bool;
        fn quic_action(self: &AttemptState, tcp_allowed: bool) -> QuicAction;
        fn mark_quic_broken(self: &AttemptState) -> bool;
        fn fail(self: &mut AttemptState, error: i32) -> bool;
        fn drain(self: &mut AttemptState, requests: usize, preconnects: usize) -> bool;
    }
}

fn new_attempts(blocked: bool) -> Box<AttemptState> {
    Box::new(AttemptState {
        availability: Availability::Available,
        tcp: TcpState::NotStarted,
        initial: 0,
        dns_finished: false,
        blocked,
        throttle_passed: false,
        has_quic_result: false,
        quic_result: OK,
        has_tcp_error: false,
        tcp_error: OK,
        final_error: OK,
    })
}

fn gate_name(gate: Gate) -> &'static str {
    match gate {
        Gate::Attempt => "Attempt",
        Gate::NoPendingJob => "NoPendingJob",
        Gate::TcpWaitingOnUdp => "TcpWaitingOnUdp",
        Gate::ThrottledForSpdy => "ThrottledForSpdy",
        Gate::ReachedGroupLimit => "ReachedGroupLimit",
        Gate::ReachedPoolLimit => "ReachedPoolLimit",
        Gate::TcpNotAllowed => "TcpNotAllowed",
        Gate::UdpSucceeded => "UdpSucceeded",
        Gate::ShuttingDown => "ShuttingDown",
        _ => "Unknown",
    }
}

fn tcp_name(tcp: TcpState) -> &'static str {
    match tcp {
        TcpState::NotStarted => "NotStarted",
        TcpState::Attempting => "Attempting",
        TcpState::SucceededAtLeastOnce => "SucceededAtLeastOnce",
        TcpState::AllEndpointsFailed => "AllEndpointsFailed",
        _ => "Unknown",
    }
}

fn initial_name(initial: u8) -> &'static str {
    const NAMES: [&str; 9] = [
        "Other",
        "CanUseQuicWithKnownVersion",
        "CanUseQuicWithKnownVersionAndSupportsSpdy",
        "CanUseQuicWithUnknownVersion",
        "CanUseQuicWithUnknownVersionAndSupportsSpdy",
        "CannotUseQuicWithKnownVersion",
        "CannotUseQuicWithKnownVersionAndSupportsSpdy",
        "CannotUseQuicWithUnknownVersion",
        "CannotUseQuicWithUnknownVersionAndSupportsSpdy",
    ];
    NAMES.get(usize::from(initial)).copied().unwrap_or("Other")
}

fn quic_error_brokenable(error: i32) -> bool {
    !matches!(error, OK | ERR_DNS_NO_MATCHING_SUPPORTED_ALPN | ERR_NETWORK_CHANGED
                    | ERR_INTERNET_DISCONNECTED | ERR_ABORTED)
}

fn pool_limit(active: usize, soft_cap: usize, additional: usize, capped: bool) -> bool {
    active >= soft_cap.saturating_add(additional) || (active >= soft_cap && capped)
}

fn enough_attempts(requests: usize, preconnect: usize, attempts: usize) -> bool {
    // A single attempt can satisfy a preconnect as well as a request.
    attempts >= requests.max(preconnect)
}

fn can_stall(gate: Gate) -> bool {
    matches!(gate, Gate::Attempt | Gate::ReachedPoolLimit)
}

fn ready_action(gate: Gate) -> Ready {
    match gate {
        Gate::Attempt => Ready::Start,
        Gate::ThrottledForSpdy => Ready::Throttle,
        Gate::ReachedGroupLimit => Ready::GroupLimit,
        Gate::ReachedPoolLimit => Ready::Reclaim,
        _ => Ready::Wait,
    }
}

fn can_fallback(has_v4: bool, slow_v4: bool, has_v6: bool, slow_v6: bool) -> bool {
    // The opposite family may share a slow slot even at the group limit.
    (has_v4 && slow_v4 && !has_v6) || (has_v6 && slow_v6 && !has_v4)
}

fn can_complete(requests: usize, preconnects: usize, slots: usize, quic: bool) -> bool {
    requests == 0 && preconnects == 0 && slots == 0 && !quic
}

impl AttemptState {
    fn mark_dns_finished(&mut self) {
        self.dns_finished = true;
    }

    fn first_attempt(&mut self, quic: bool, known: bool, spdy: bool) -> u8 {
        // Persisted InitialAttemptState ordinals. Zero is reserved for Other.
        self.initial = 1 + 4 * u8::from(!quic) + 2 * u8::from(!known) + u8::from(spdy);
        self.initial
    }

    fn mark_tcp_started(&mut self) {
        self.tcp = TcpState::Attempting;
    }

    fn mark_tcp_success(&mut self) {
        if self.tcp == TcpState::Attempting {
            self.tcp = TcpState::SucceededAtLeastOnce;
        }
    }

    fn record_tcp_error(&mut self, error: i32) {
        self.has_tcp_error = true;
        self.tcp_error = error;
    }

    fn tcp_failure(&mut self, result: i32, certificate: bool) -> TcpFailure {
        if self.availability != Availability::Available {
            TcpFailure::Ignore
        } else if result == ERR_SSL_CLIENT_AUTH_CERT_NEEDED {
            TcpFailure::NeedClientAuth
        } else if certificate {
            TcpFailure::Certificate
        } else {
            self.record_tcp_error(result);
            TcpFailure::Retry
        }
    }

    fn no_endpoint(&mut self, slots: usize, quic_attempt: bool) -> bool {
        if self.dns_finished && slots == 0 {
            self.tcp = TcpState::AllEndpointsFailed;
        }
        self.tcp == TcpState::AllEndpointsFailed && !quic_attempt
    }

    // The stages preserve lazy native observations. Do not query
    // HttpServerProperties until there is demand for another TCP attempt.
    fn precheck(&self, tcp_allowed: bool, quic_allowed: bool) -> Gate {
        if self.availability != Availability::Available {
            Gate::ShuttingDown
        } else if !tcp_allowed {
            Gate::TcpNotAllowed
        } else if quic_allowed && self.has_quic_result && self.quic_result == OK {
            Gate::UdpSucceeded
        } else {
            Gate::Attempt
        }
    }

    fn check_limits(
        &self,
        fast: usize,
        supports_spdy: bool,
        respect: bool,
        group_full: bool,
        pool_full: bool,
    ) -> Gate {
        if supports_spdy && fast != 0 && !self.throttle_passed {
            Gate::ThrottledForSpdy
        } else if self.blocked {
            Gate::TcpWaitingOnUdp
        } else if respect && group_full {
            Gate::ReachedGroupLimit
        } else if respect && pool_full {
            Gate::ReachedPoolLimit
        } else {
            Gate::Attempt
        }
    }

    fn throttle_elapsed(&mut self) {
        self.throttle_passed = true;
    }

    fn allow_tcp(&mut self) {
        self.blocked = false;
    }

    fn start_delay(&self, running: bool, tcp_allowed: bool) -> bool {
        self.blocked && !running && tcp_allowed
    }

    fn may_attempt_quic(&self, quic_allowed: bool) -> bool {
        self.availability == Availability::Available && quic_allowed && !self.has_quic_result
    }

    fn finish_quic(&mut self, result: i32, overwrite: bool) -> bool {
        if self.has_quic_result && !overwrite {
            return false;
        }
        self.has_quic_result = true;
        self.quic_result = result;
        true
    }

    fn quic_action(&self, tcp_allowed: bool) -> QuicAction {
        if self.availability != Availability::Available {
            QuicAction::CompleteLater
        } else if self.quic_result == OK {
            QuicAction::NotifySession
        } else if self.tcp == TcpState::AllEndpointsFailed || !tcp_allowed {
            QuicAction::Fail
        } else if self.blocked {
            QuicAction::ResumeTcp
        } else {
            QuicAction::CompleteLater
        }
    }

    fn mark_quic_broken(&self) -> bool {
        self.has_quic_result
            && self.tcp == TcpState::SucceededAtLeastOnce
            && quic_error_brokenable(self.quic_result)
    }

    fn fail(&mut self, error: i32) -> bool {
        // A network change can arrive while a different failure is being
        // delivered. Jobs must all observe the first error.
        if self.availability == Availability::Failing {
            return false;
        }
        self.final_error = error;
        self.availability = Availability::Failing;
        true
    }

    fn drain(&mut self, requests: usize, preconnects: usize) -> bool {
        if requests != 0 || preconnects != 0 || self.availability != Availability::Available {
            return false;
        }
        self.availability = Availability::Draining;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use errors::{ERR_CONNECTION_FAILED, ERR_FAILED};

    #[test]
    fn initial_histogram_and_diagnostic_strings() {
        for (i, (quic, known, spdy)) in [
            (true, true, false),
            (true, true, true),
            (true, false, false),
            (true, false, true),
            (false, true, false),
            (false, true, true),
            (false, false, false),
            (false, false, true),
        ]
        .into_iter()
        .enumerate()
        {
            let mut state = new_attempts(false);
            let initial = state.first_attempt(quic, known, spdy);
            assert_eq!(usize::from(initial), i + 1);
            let text = initial_name(initial);
            assert_eq!(text.starts_with("CanUseQuic"), quic);
            assert_eq!(text.contains("WithKnownVersion"), known);
            assert_eq!(text.ends_with("AndSupportsSpdy"), spdy);
        }
        assert_eq!(gate_name(Gate::TcpWaitingOnUdp), "TcpWaitingOnUdp");
        assert_eq!(tcp_name(TcpState::SucceededAtLeastOnce), "SucceededAtLeastOnce");
    }

    #[test]
    fn caps_and_parallel_fallback_do_not_consume_extra_slots() {
        for soft in 0..5 {
            for additional in 0..5 {
                for active in 0..10 {
                    for capped in [false, true] {
                        let hard = soft + additional;
                        let expected = if active >= hard {
                            true
                        } else if active < soft {
                            false
                        } else {
                            capped
                        };
                        assert_eq!(pool_limit(active, soft, additional, capped), expected);
                    }
                }
            }
        }
        assert!(can_fallback(true, true, false, false));
        assert!(can_fallback(false, false, true, true));
        assert!(!can_fallback(true, true, true, true));
        assert!(!can_fallback(false, false, true, false));
        assert!(!can_fallback(false, false, false, false));
        assert!(enough_attempts(3, 2, 3));
        assert!(!enough_attempts(1, 3, 2));
        assert!(enough_attempts(0, 0, 0));
        assert!(can_stall(Gate::Attempt));
        assert!(can_stall(Gate::ReachedPoolLimit));
        assert!(!can_stall(Gate::ReachedGroupLimit));
        assert_eq!(ready_action(Gate::NoPendingJob), Ready::Wait);
        assert_eq!(ready_action(Gate::ReachedPoolLimit), Ready::Reclaim);
    }

    #[test]
    fn throttle_then_quic_delay_then_group_limit_then_pool_limit() {
        let mut state = new_attempts(true);
        assert!(state.start_delay(false, true));
        assert!(!state.start_delay(true, true));
        assert!(!state.start_delay(false, false));
        assert_eq!(state.check_limits(1, true, true, true, true), Gate::ThrottledForSpdy);
        assert_eq!(state.check_limits(0, true, true, true, true), Gate::TcpWaitingOnUdp);
        state.throttle_elapsed();
        assert_eq!(state.check_limits(1, true, true, true, true), Gate::TcpWaitingOnUdp);
        state.allow_tcp();
        assert!(!state.start_delay(false, true));
        assert_eq!(state.check_limits(1, true, true, true, true), Gate::ReachedGroupLimit);
        assert_eq!(state.check_limits(1, true, true, false, true), Gate::ReachedPoolLimit);
        assert_eq!(state.check_limits(1, true, false, true, true), Gate::Attempt);
        assert_eq!(state.check_limits(1, true, true, false, false), Gate::Attempt);
    }

    #[test]
    fn partial_resolution_does_not_exhaust_tcp_or_supersede_in_flight_quic() {
        let mut state = new_attempts(true);
        state.mark_tcp_started();
        assert_eq!(state.tcp_failure(ERR_CONNECTION_FAILED, false), TcpFailure::Retry);
        assert!(state.has_tcp_error);
        assert!(!state.no_endpoint(0, false));
        assert_eq!(state.tcp, TcpState::Attempting);
        state.mark_dns_finished();
        assert!(!state.no_endpoint(1, false));
        assert_eq!(state.tcp, TcpState::Attempting);
        assert!(!state.no_endpoint(0, true));
        assert_eq!(state.tcp, TcpState::AllEndpointsFailed);
        assert!(state.finish_quic(ERR_FAILED, false));
        assert_eq!(state.quic_action(true), QuicAction::Fail);
        assert!(state.no_endpoint(0, false));
        assert!(!state.mark_quic_broken());
    }

    #[test]
    fn quic_result_can_only_be_replaced_by_an_explicit_overwrite() {
        let mut state = new_attempts(true);
        assert!(state.may_attempt_quic(true));
        assert!(state.finish_quic(ERR_FAILED, false));
        assert_eq!(state.quic_action(false), QuicAction::Fail);
        assert_eq!(state.quic_action(true), QuicAction::ResumeTcp);
        state.allow_tcp();
        assert_eq!(state.quic_action(true), QuicAction::CompleteLater);
        assert!(!state.finish_quic(ERR_ABORTED, false));
        assert_eq!(state.quic_result, ERR_FAILED);
        assert!(!state.may_attempt_quic(true));
        assert!(state.finish_quic(OK, true));
        assert_eq!(state.quic_action(true), QuicAction::NotifySession);
        assert_eq!(state.precheck(true, true), Gate::UdpSucceeded);
        assert_eq!(state.precheck(true, false), Gate::Attempt);
        assert_eq!(state.precheck(false, true), Gate::TcpNotAllowed);
    }

    #[test]
    fn broken_quic_requires_tcp_success_and_a_non_transient_error() {
        for error in [
            OK,
            ERR_ABORTED,
            ERR_NETWORK_CHANGED,
            ERR_INTERNET_DISCONNECTED,
            ERR_DNS_NO_MATCHING_SUPPORTED_ALPN,
            ERR_CONNECTION_FAILED,
        ] {
            let mut state = new_attempts(false);
            state.finish_quic(error, false);
            assert!(!state.mark_quic_broken());
            state.mark_tcp_started();
            assert!(!state.mark_quic_broken());
            state.mark_tcp_success();
            assert_eq!(state.mark_quic_broken(), error == ERR_CONNECTION_FAILED);
        }
    }

    #[test]
    fn first_final_error_survives_late_callbacks_and_network_changes() {
        let mut state = new_attempts(false);
        assert!(!state.drain(1, 0));
        assert!(!state.drain(0, 1));
        assert_eq!(state.tcp_failure(ERR_SSL_CLIENT_AUTH_CERT_NEEDED, false),
                   TcpFailure::NeedClientAuth);
        assert_eq!(state.tcp_failure(errors::ERR_CERT_DATE_INVALID, true),
                   TcpFailure::Certificate);
        assert!(!state.has_tcp_error);
        assert!(state.drain(0, 0));
        assert!(!state.drain(0, 0));
        assert!(state.fail(ERR_FAILED));
        assert!(!state.fail(ERR_NETWORK_CHANGED));
        assert_eq!(state.final_error, ERR_FAILED);
        assert_eq!(state.tcp_failure(ERR_CONNECTION_FAILED, false), TcpFailure::Ignore);
        assert_eq!(state.precheck(true, true), Gate::ShuttingDown);
        assert!(!state.may_attempt_quic(true));
        assert_eq!(state.quic_action(true), QuicAction::CompleteLater);
        assert!(!can_complete(0, 0, 0, true));
        assert!(!can_complete(0, 0, 1, false));
        assert!(can_complete(0, 0, 0, false));
    }
}
