// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Connection scheduling for a single HttpStreamPool destination.
//!
//! The native manager owns sockets, jobs and timers. It applies the returned
//! actions after each call, so synchronous socket completions and job
//! notifications can reenter the scheduler without an outstanding Rust borrow.

#[cxx::bridge(namespace = "net::stream_pool_attempts")]
mod ffi {
    #[repr(u8)]
    enum Availability {
        Available = 0,
        Draining = 1,
        Failing = 2,
    }

    // The discriminants are used in trace and NetLog events.
    #[repr(i32)]
    enum CanAttemptResult {
        kAttempt = 0,
        kNoPendingJob = 1,
        kTcpWaitingOnUdp = 2,
        kThrottledForSpdy = 3,
        kReachedGroupLimit = 4,
        kReachedPoolLimit = 5,
        kTcpNotAllowed = 6,
        kUdpSucceeded = 7,
        kShuttingDown = 8,
    }

    #[repr(i32)]
    enum TcpBasedAttemptState {
        kNotStarted,
        kAttempting,
        kSucceededAtLeastOnce,
        kAllEndpointsFailed,
    }

    struct ErrorCode {
        present: bool,
        value: i32,
    }

    struct AttemptSnapshot {
        availability: Availability,
        tcp_state: TcpBasedAttemptState,
        tcp_blocked: bool,
        final_error: ErrorCode,
        last_tcp_error: ErrorCode,
        quic_result: ErrorCode,
    }

    struct TcpDemand {
        request_jobs: usize,
        max_preconnect_attempts: usize,
        non_slow_slots: usize,
        tcp_allowed: bool,
        quic_allowed: bool,
        using_tls: bool,
    }

    #[repr(u8)]
    enum SpdySupport {
        Unknown,
        Supported,
        Unsupported,
    }

    struct TcpLimits {
        respect_limits: bool,
        group_at_limit: bool,
        pool_at_limit: bool,
    }

    struct TcpAdmission {
        result: CanAttemptResult,
        needs_spdy_support: bool,
    }

    #[repr(u8)]
    enum SlotAttempt {
        Absent,
        Active,
        Slow,
    }

    struct SlotState {
        ipv4: SlotAttempt,
        ipv6: SlotAttempt,
    }

    struct TcpCompletion {
        mark_slow_endpoint_succeeded: bool,
        remove_slot: bool,
        update_pool_after_release: bool,
    }

    #[repr(u8)]
    enum TcpFailureKind {
        Network,
        ClientAuth,
        Certificate,
    }

    #[repr(u8)]
    enum TcpFailureAction {
        Ignore,
        Retry,
        ReportClientAuth,
        ReportCertificate,
    }

    #[repr(u8)]
    enum QuicStartAction {
        Wait,
        Start,
        NoMatchingAlpn,
    }

    #[repr(u8)]
    enum QuicCompletionAction {
        CompleteLater,
        UseSession,
        Fail,
        ResumeTcp,
    }

    extern "Rust" {
        type Scheduler;

        fn new_scheduler(delay_tcp: bool) -> Box<Scheduler>;
        fn snapshot(self: &Scheduler) -> AttemptSnapshot;
        fn availability(self: &Scheduler) -> Availability;
        fn final_error(self: &Scheduler) -> i32;
        fn begin_failure(self: &mut Scheduler, error: i32) -> bool;
        fn begin_draining(self: &mut Scheduler, has_jobs: bool) -> bool;

        fn tcp_admission(
            self: &Scheduler,
            demand: TcpDemand,
            spdy: SpdySupport,
            limits: TcpLimits,
        ) -> TcpAdmission;
        fn can_stall_for_pool(result: CanAttemptResult) -> bool;
        fn required_tcp_attempts(request_jobs: usize, max_preconnect_attempts: usize) -> usize;
        fn can_start_fallback(slots: &[SlotState]) -> bool;
        fn find_reusable_slot(slots: &[SlotState], ipv4: bool) -> usize;
        fn initial_attempt_state(
            quic_allowed: bool,
            known_version: bool,
            supports_spdy: bool,
        ) -> u8;
        fn tcp_has_not_started(self: &Scheduler) -> bool;
        fn mark_tcp_started(self: &mut Scheduler);
        fn tcp_endpoints_exhausted(
            self: &mut Scheduler,
            resolution_finished: bool,
            has_tcp_slots: bool,
            quic_in_flight: bool,
        ) -> ErrorCode;
        fn tcp_completion(success: bool, slow: bool, has_other_attempt: bool) -> TcpCompletion;
        fn tcp_succeeded(self: &mut Scheduler);
        fn record_aborted_tcp_attempt(self: &mut Scheduler, error: i32);
        fn tcp_failed(self: &mut Scheduler, kind: TcpFailureKind, error: i32) -> TcpFailureAction;
        fn spdy_throttle_elapsed(self: &mut Scheduler);
        fn tcp_blocked(self: &Scheduler) -> bool;
        fn should_start_tcp_delay(self: &Scheduler, running: bool, tcp_allowed: bool) -> bool;
        fn unblock_tcp(self: &mut Scheduler);
        fn tcp_delay_elapsed(self: &mut Scheduler);

        fn can_consider_quic(self: &Scheduler, quic_allowed: bool) -> bool;
        fn quic_start_action(has_endpoint: bool, resolution_finished: bool) -> QuicStartAction;
        fn complete_quic(
            self: &mut Scheduler,
            result: i32,
            overwrite: bool,
            quic_in_flight: bool,
        ) -> bool;
        fn quic_result(self: &Scheduler) -> ErrorCode;
        fn quic_completion_action(self: &Scheduler, tcp_allowed: bool) -> QuicCompletionAction;
        fn quic_result_for_brokenness(self: &Scheduler) -> ErrorCode;
    }
}

use ffi::{
    AttemptSnapshot, Availability, CanAttemptResult, ErrorCode, QuicCompletionAction,
    QuicStartAction, SlotAttempt, SlotState, SpdySupport, TcpAdmission, TcpBasedAttemptState,
    TcpCompletion, TcpDemand, TcpFailureAction, TcpFailureKind, TcpLimits,
};

// net::OK. All other result codes are supplied by Chromium.
const OK: i32 = 0;

pub struct Scheduler {
    availability: Availability,
    tcp_state: TcpBasedAttemptState,
    final_error: Option<i32>,
    last_tcp_error: Option<i32>,
    quic_result: Option<i32>,
    tcp_blocked: bool,
    spdy_throttle_elapsed: bool,
}

fn error_code(error: Option<i32>) -> ErrorCode {
    ErrorCode { present: error.is_some(), value: error.unwrap_or_default() }
}

fn new_scheduler(delay_tcp: bool) -> Box<Scheduler> {
    Box::new(Scheduler {
        availability: Availability::Available,
        tcp_state: TcpBasedAttemptState::kNotStarted,
        final_error: None,
        last_tcp_error: None,
        quic_result: None,
        tcp_blocked: delay_tcp,
        spdy_throttle_elapsed: false,
    })
}

impl Scheduler {
    fn snapshot(&self) -> AttemptSnapshot {
        AttemptSnapshot {
            availability: self.availability,
            tcp_state: self.tcp_state,
            tcp_blocked: self.tcp_blocked,
            final_error: error_code(self.final_error),
            last_tcp_error: error_code(self.last_tcp_error),
            quic_result: self.quic_result(),
        }
    }

    fn availability(&self) -> Availability {
        self.availability
    }

    fn final_error(&self) -> i32 {
        self.final_error.expect("attempt manager must be failing")
    }

    fn begin_failure(&mut self, error: i32) -> bool {
        if self.availability == Availability::Failing {
            return false;
        }
        assert!(self.final_error.is_none());
        self.final_error = Some(error);
        self.availability = Availability::Failing;
        true
    }

    fn begin_draining(&mut self, has_jobs: bool) -> bool {
        if has_jobs || self.availability != Availability::Available {
            return false;
        }
        self.availability = Availability::Draining;
        true
    }

    fn tcp_demand(&self, demand: &TcpDemand) -> CanAttemptResult {
        if self.availability != Availability::Available {
            return CanAttemptResult::kShuttingDown;
        }
        if !demand.tcp_allowed {
            return CanAttemptResult::kTcpNotAllowed;
        }
        if demand.quic_allowed && self.quic_result == Some(OK) {
            return CanAttemptResult::kUdpSucceeded;
        }
        if required_tcp_attempts(demand.request_jobs, demand.max_preconnect_attempts)
            <= demand.non_slow_slots
        {
            return CanAttemptResult::kNoPendingJob;
        }
        CanAttemptResult::kAttempt
    }

    // Native code only reads the cached server property once demand is known.
    fn tcp_admission(
        &self,
        demand: TcpDemand,
        spdy: SpdySupport,
        limits: TcpLimits,
    ) -> TcpAdmission {
        let demand_result = self.tcp_demand(&demand);
        if demand_result != CanAttemptResult::kAttempt {
            return TcpAdmission { result: demand_result, needs_spdy_support: false };
        }
        if spdy == SpdySupport::Unknown {
            return TcpAdmission { result: CanAttemptResult::kAttempt, needs_spdy_support: true };
        }
        let supports_spdy = spdy == SpdySupport::Supported;
        assert!(!supports_spdy || demand.using_tls);
        let result = self.tcp_admission_after_demand(supports_spdy, demand.non_slow_slots, limits);
        TcpAdmission { result, needs_spdy_support: false }
    }

    fn tcp_admission_after_demand(
        &self,
        supports_spdy: bool,
        non_slow_slots: usize,
        limits: TcpLimits,
    ) -> CanAttemptResult {
        if supports_spdy && non_slow_slots > 0 && !self.spdy_throttle_elapsed {
            return CanAttemptResult::kThrottledForSpdy;
        }
        if self.tcp_blocked {
            return CanAttemptResult::kTcpWaitingOnUdp;
        }
        if limits.respect_limits {
            if limits.group_at_limit {
                return CanAttemptResult::kReachedGroupLimit;
            }
            if limits.pool_at_limit {
                return CanAttemptResult::kReachedPoolLimit;
            }
        }
        CanAttemptResult::kAttempt
    }

    fn tcp_has_not_started(&self) -> bool {
        self.tcp_state == TcpBasedAttemptState::kNotStarted
    }

    fn mark_tcp_started(&mut self) {
        self.tcp_state = TcpBasedAttemptState::kAttempting;
    }

    fn tcp_endpoints_exhausted(
        &mut self,
        resolution_finished: bool,
        has_tcp_slots: bool,
        quic_in_flight: bool,
    ) -> ErrorCode {
        if resolution_finished && !has_tcp_slots {
            self.tcp_state = TcpBasedAttemptState::kAllEndpointsFailed;
        }
        if self.tcp_state == TcpBasedAttemptState::kAllEndpointsFailed && !quic_in_flight {
            return error_code(Some(self.last_tcp_error.expect("no recorded TCP error")));
        }
        error_code(None)
    }

    fn tcp_succeeded(&mut self) {
        assert!(self.tcp_state != TcpBasedAttemptState::kAllEndpointsFailed);
        if self.tcp_state == TcpBasedAttemptState::kAttempting {
            self.tcp_state = TcpBasedAttemptState::kSucceededAtLeastOnce;
        }
    }

    fn record_aborted_tcp_attempt(&mut self, error: i32) {
        self.last_tcp_error = Some(error);
    }

    fn tcp_failed(&mut self, kind: TcpFailureKind, error: i32) -> TcpFailureAction {
        if self.availability != Availability::Available {
            return TcpFailureAction::Ignore;
        }
        match kind {
            TcpFailureKind::ClientAuth => TcpFailureAction::ReportClientAuth,
            TcpFailureKind::Certificate => TcpFailureAction::ReportCertificate,
            TcpFailureKind::Network => {
                self.last_tcp_error = Some(error);
                TcpFailureAction::Retry
            }
            _ => unreachable!("invalid TCP failure kind"),
        }
    }

    fn spdy_throttle_elapsed(&mut self) {
        assert!(!self.spdy_throttle_elapsed);
        self.spdy_throttle_elapsed = true;
    }

    fn tcp_blocked(&self) -> bool {
        self.tcp_blocked
    }

    fn should_start_tcp_delay(&self, running: bool, tcp_allowed: bool) -> bool {
        self.tcp_blocked && !running && tcp_allowed
    }

    fn unblock_tcp(&mut self) {
        self.tcp_blocked = false;
    }

    fn tcp_delay_elapsed(&mut self) {
        assert!(self.tcp_blocked);
        self.unblock_tcp();
    }

    fn can_consider_quic(&self, quic_allowed: bool) -> bool {
        self.availability == Availability::Available && quic_allowed && self.quic_result.is_none()
    }

    fn complete_quic(&mut self, result: i32, overwrite: bool, quic_in_flight: bool) -> bool {
        if let Some(previous) = self.quic_result {
            if !overwrite {
                assert!(!quic_in_flight, "a completed QUIC attempt must have released its slot");
                assert!(result != OK, "QUIC cannot report success on a second completion");
                assert!(previous != OK, "QUIC already completed successfully");
                return false;
            }
        }
        self.quic_result = Some(result);
        true
    }

    fn quic_result(&self) -> ErrorCode {
        error_code(self.quic_result)
    }

    fn quic_completion_action(&self, tcp_allowed: bool) -> QuicCompletionAction {
        if self.availability != Availability::Available {
            return QuicCompletionAction::CompleteLater;
        }
        if self.quic_result == Some(OK) {
            return QuicCompletionAction::UseSession;
        }
        if self.tcp_state == TcpBasedAttemptState::kAllEndpointsFailed || !tcp_allowed {
            return QuicCompletionAction::Fail;
        }
        if self.tcp_blocked {
            return QuicCompletionAction::ResumeTcp;
        }
        QuicCompletionAction::CompleteLater
    }

    fn quic_result_for_brokenness(&self) -> ErrorCode {
        if self.tcp_state == TcpBasedAttemptState::kSucceededAtLeastOnce {
            return self.quic_result();
        }
        error_code(None)
    }
}

fn can_stall_for_pool(result: CanAttemptResult) -> bool {
    matches!(result, CanAttemptResult::kAttempt | CanAttemptResult::kReachedPoolLimit)
}

fn required_tcp_attempts(request_jobs: usize, max_preconnect_attempts: usize) -> usize {
    request_jobs.max(max_preconnect_attempts)
}

fn can_start_fallback(slots: &[SlotState]) -> bool {
    slots.iter().any(|slot| {
        (slot.ipv4 == SlotAttempt::Slow && slot.ipv6 == SlotAttempt::Absent)
            || (slot.ipv6 == SlotAttempt::Slow && slot.ipv4 == SlotAttempt::Absent)
    })
}

// The native slice follows the slot container's order.
fn find_reusable_slot(slots: &[SlotState], ipv4: bool) -> usize {
    slots
        .iter()
        .position(|slot| {
            let attempt = if ipv4 { slot.ipv4 } else { slot.ipv6 };
            attempt == SlotAttempt::Absent
        })
        .unwrap_or(slots.len())
}

fn initial_attempt_state(quic_allowed: bool, known_version: bool, supports_spdy: bool) -> u8 {
    // Matches AttemptManager::InitialAttemptState, whose values are persisted.
    1 + 4 * u8::from(!quic_allowed) + 2 * u8::from(!known_version) + u8::from(supports_spdy)
}

fn tcp_completion(success: bool, slow: bool, has_other_attempt: bool) -> TcpCompletion {
    TcpCompletion {
        mark_slow_endpoint_succeeded: success && slow,
        remove_slot: success || !has_other_attempt,
        update_pool_after_release: !success && !has_other_attempt,
    }
}

fn quic_start_action(has_endpoint: bool, resolution_finished: bool) -> QuicStartAction {
    if has_endpoint {
        QuicStartAction::Start
    } else if resolution_finished {
        QuicStartAction::NoMatchingAlpn
    } else {
        QuicStartAction::Wait
    }
}
