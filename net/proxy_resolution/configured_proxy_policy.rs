// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::configured_proxy_policy")]
mod ffi {
    #[derive(PartialEq, Eq)]
    enum InitPhase {
        Idle,
        BeginDecision,
        Deciding,
        Predecided,
        Creating,
    }
    enum InitAction {
        Decide,
        AcceptDecision,
        CreateResolver,
        ResetResolver,
        Return,
    }
    struct PollDelay {
        seconds: i64,
        use_timer: bool,
    }
    enum PollAction {
        Wait,
        ScheduleTimer,
        CheckActivityAge,
    }
    enum ScriptChange {
        Changed,
        Unchanged,
        CompareScript,
    }
    enum SyncStep {
        OverrideRules,
        DynamicRules,
        Fallback,
        Pending,
    }
    enum FallbackAction {
        BypassOrError,
        Block,
        UseDirect,
        UseManual,
        UsePac,
    }
    struct Fallback {
        action: FallbackAction,
        permanent_error: i32,
    }
    enum PacInitResult {
        UseEffectiveConfig,
        Block,
        UseManual,
    }
    enum FailedResult {
        KeepError,
        Block,
        BlockAborted,
        UseDirect,
    }
    enum Recovery {
        None,
        RestartConfiguration,
        BackOff,
    }
    enum ConfigChange {
        Reinitialize,
        DeferRoutes,
        UpdateRoutes,
    }
    enum RequestAction {
        Return,
        WaitForRoutes,
        TrySynchronous,
    }
    #[derive(PartialEq, Eq)]
    enum DnsProgress {
        Satisfied,
        Failed,
        Pending,
    }

    extern "Rust" {
        type ServicePolicy;
        fn new_service_policy() -> Box<ServicePolicy>;
        fn is_uninitialized(self: &ServicePolicy) -> bool;
        fn pac_ready(self: &ServicePolicy) -> bool;
        fn initializing_pac(self: &ServicePolicy) -> bool;
        fn wait_for_config(self: &mut ServicePolicy);
        fn wait_for_pac(self: &mut ServicePolicy);
        fn set_ready(self: &mut ServicePolicy, permanent_error: i32);
        fn clear_permanent_error(self: &mut ServicePolicy);
        fn reset_config(self: &mut ServicePolicy);
        fn begin_sync(self: &ServicePolicy, updating_routes: bool, bypass: bool) -> SyncStep;
        fn config_change(self: &ServicePolicy, routes_only: bool) -> ConfigChange;
        fn fallback(
            self: &ServicePolicy,
            automatic: bool,
            mandatory: bool,
            backoff_enabled: bool,
        ) -> Fallback;
        fn can_reset_backoff(self: &ServicePolicy, backoff_enabled: bool) -> bool;
        fn record_runtime_failure(self: &mut ServicePolicy) -> i64;
        fn retry_timer_fired(self: &mut ServicePolicy);
        fn reset_retry(self: &mut ServicePolicy);
        fn preserve_retry_for_next_reset(self: &mut ServicePolicy);
        fn should_reset_retry(self: &mut ServicePolicy) -> bool;

        fn advance_init(phase: &mut InitPhase, succeeded: bool) -> InitAction;
        fn default_poll_delay(succeeded: bool, current_delay_us: i64) -> PollDelay;
        fn poll_action(use_timer: bool, activity: bool, in_flight: bool) -> PollAction;
        fn script_change(previous_error: i32, error: i32) -> ScriptChange;
        fn after_pac_init(succeeded: bool, mandatory: bool) -> PacInitResult;
        fn failed_result(
            aborted_during_teardown: bool,
            has_config: bool,
            mandatory: bool,
        ) -> FailedResult;
        fn recovery(terminated: bool, script_failed: bool, backoff_enabled: bool) -> Recovery;

        fn after_override_rules(pending: bool, selected_proxy: bool, ready: bool) -> RequestAction;
        fn observe_dns(
            progress: DnsProgress,
            available: bool,
            expects_empty: bool,
            empty: bool,
        ) -> DnsProgress;
    }
}

use ffi::{
    ConfigChange, DnsProgress, FailedResult, Fallback, FallbackAction, InitAction, InitPhase,
    PacInitResult, PollAction, PollDelay, Recovery, RequestAction, ScriptChange, SyncStep,
};

#[derive(Default, PartialEq, Eq)]
enum PacState {
    #[default]
    Uninitialized,
    WaitingForConfig,
    InitializingPac,
    Ready,
}

#[derive(Default)]
struct ServicePolicy {
    pac_state: PacState,
    permanent_error: i32,
    retry_step: usize,
    failed_this_load: bool,
    preserve_retry: bool,
}

const RETRY_SECONDS: [i64; 4] = [8, 32, 2 * 60, 4 * 60 * 60];

fn new_service_policy() -> Box<ServicePolicy> {
    Box::default()
}

impl ServicePolicy {
    fn is_uninitialized(&self) -> bool {
        self.pac_state == PacState::Uninitialized
    }

    fn pac_ready(&self) -> bool {
        self.pac_state == PacState::Ready
    }

    fn initializing_pac(&self) -> bool {
        self.pac_state == PacState::InitializingPac
    }

    fn wait_for_config(&mut self) {
        self.pac_state = PacState::WaitingForConfig;
    }

    fn wait_for_pac(&mut self) {
        self.pac_state = PacState::InitializingPac;
    }

    fn set_ready(&mut self, permanent_error: i32) {
        self.permanent_error = permanent_error;
        self.pac_state = PacState::Ready;
    }

    fn clear_permanent_error(&mut self) {
        self.permanent_error = 0;
    }

    fn reset_config(&mut self) {
        self.pac_state = PacState::Uninitialized;
    }

    fn begin_sync(&self, updating_routes: bool, bypass: bool) -> SyncStep {
        if !self.pac_ready() || updating_routes {
            SyncStep::Pending
        } else if bypass {
            SyncStep::DynamicRules
        } else {
            SyncStep::OverrideRules
        }
    }

    fn config_change(&self, routes_only: bool) -> ConfigChange {
        match (routes_only, self.pac_ready()) {
            (false, _) => ConfigChange::Reinitialize,
            (true, false) => ConfigChange::DeferRoutes,
            (true, true) => ConfigChange::UpdateRoutes,
        }
    }

    fn fallback(&self, automatic: bool, mandatory: bool, backoff_enabled: bool) -> Fallback {
        let action = if self.permanent_error != 0 {
            FallbackAction::BypassOrError
        } else if !automatic {
            FallbackAction::UseManual
        } else if !backoff_enabled || !self.failed_this_load {
            FallbackAction::UsePac
        } else if mandatory {
            FallbackAction::Block
        } else {
            FallbackAction::UseDirect
        };
        Fallback { action, permanent_error: self.permanent_error }
    }

    fn can_reset_backoff(&self, backoff_enabled: bool) -> bool {
        backoff_enabled && !self.failed_this_load
    }

    fn record_runtime_failure(&mut self) -> i64 {
        // Stay blocked until the retry timer callback executes, even if its
        // deadline has already passed.
        if self.failed_this_load {
            return 0;
        }
        self.failed_this_load = true;
        let delay = RETRY_SECONDS[self.retry_step];
        self.retry_step = (self.retry_step + 1).min(RETRY_SECONDS.len() - 1);
        delay
    }

    fn retry_timer_fired(&mut self) {
        self.failed_this_load = false;
    }

    fn reset_retry(&mut self) {
        self.retry_step = 0;
        self.failed_this_load = false;
    }

    fn preserve_retry_for_next_reset(&mut self) {
        self.preserve_retry = true;
    }

    fn should_reset_retry(&mut self) -> bool {
        !std::mem::take(&mut self.preserve_retry)
    }
}

fn advance_init(phase: &mut InitPhase, succeeded: bool) -> InitAction {
    let (next, action) = match *phase {
        InitPhase::BeginDecision => (InitPhase::Deciding, InitAction::Decide),
        InitPhase::Deciding if succeeded => (InitPhase::Creating, InitAction::AcceptDecision),
        InitPhase::Predecided if succeeded => (InitPhase::Creating, InitAction::CreateResolver),
        InitPhase::Creating if !succeeded => (InitPhase::Idle, InitAction::ResetResolver),
        InitPhase::Deciding | InitPhase::Predecided | InitPhase::Creating => {
            (InitPhase::Idle, InitAction::Return)
        }
        _ => unreachable!("PAC init must be active"),
    };
    *phase = next;
    action
}

fn default_poll_delay(succeeded: bool, current_delay_us: i64) -> PollDelay {
    let (seconds, use_timer) = if succeeded {
        (12 * 60 * 60, false)
    } else if current_delay_us < 0 {
        (RETRY_SECONDS[0], true)
    } else {
        let next = match current_delay_us / 1_000_000 {
            8 => RETRY_SECONDS[1],
            32 => RETRY_SECONDS[2],
            _ => RETRY_SECONDS[3],
        };
        (next, false)
    };
    PollDelay { seconds, use_timer }
}

fn poll_action(use_timer: bool, activity: bool, in_flight: bool) -> PollAction {
    match (use_timer, activity, in_flight) {
        (true, false, _) => PollAction::ScheduleTimer,
        (false, true, false) => PollAction::CheckActivityAge,
        _ => PollAction::Wait,
    }
}

fn script_change(previous_error: i32, error: i32) -> ScriptChange {
    if error != previous_error {
        ScriptChange::Changed
    } else if error == 0 {
        ScriptChange::CompareScript
    } else {
        ScriptChange::Unchanged
    }
}

fn after_pac_init(succeeded: bool, mandatory: bool) -> PacInitResult {
    match (succeeded, mandatory) {
        (true, _) => PacInitResult::UseEffectiveConfig,
        (false, true) => PacInitResult::Block,
        (false, false) => PacInitResult::UseManual,
    }
}

fn failed_result(aborted_during_teardown: bool, has_config: bool, mandatory: bool) -> FailedResult {
    match (aborted_during_teardown, has_config, mandatory) {
        (_, true, false) => FailedResult::UseDirect,
        (_, true, true) => FailedResult::Block,
        (true, false, _) => FailedResult::BlockAborted,
        _ => FailedResult::KeepError,
    }
}

fn recovery(terminated: bool, script_failed: bool, backoff_enabled: bool) -> Recovery {
    match (terminated, script_failed, backoff_enabled) {
        (true, _, _) => Recovery::RestartConfiguration,
        (false, true, true) => Recovery::BackOff,
        _ => Recovery::None,
    }
}

fn after_override_rules(pending: bool, selected_proxy: bool, ready: bool) -> RequestAction {
    match (pending, selected_proxy, ready) {
        (true, _, _) | (_, true, _) => RequestAction::Return,
        (false, false, false) => RequestAction::WaitForRoutes,
        (false, false, true) => RequestAction::TrySynchronous,
    }
}

fn observe_dns(
    progress: DnsProgress,
    available: bool,
    expects_empty: bool,
    empty: bool,
) -> DnsProgress {
    if !available {
        // Wait for every probe of the first matching rule, even if an earlier
        // probe already ruled it out.
        DnsProgress::Pending
    } else if progress == DnsProgress::Satisfied && empty == expects_empty {
        DnsProgress::Satisfied
    } else {
        DnsProgress::Failed
    }
}
