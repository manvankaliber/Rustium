// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

mod proxy_override_request;

#[cxx::bridge(namespace = "net::configured_proxy_rust")]
mod ffi {
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum InitAction {
        Done,
        Decide,
        CaptureAndCreate,
        Create,
        Finish,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum SyncAction {
        Override,
        Dynamic,
        CheckPermanent,
        PermanentBypass,
        ReturnPermanent,
        CheckAutomatic,
        CheckBackoff,
        CheckMandatory,
        Direct,
        Mandatory,
        Manual,
        Pending,
        Success,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum SyncPhase {
        Start,
        Override,
        Dynamic,
        Permanent,
        Bypass,
        Automatic,
        Backoff,
        Mandatory,
        Done,
    }
    struct SyncState {
        phase: SyncPhase,
        ready: bool,
        bypass_override: bool,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum UpdateAction {
        Reinitialize,
        WaitPac,
        UpdateDynamic,
        CancelJobs,
        Resume,
        Done,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum InitResultAction {
        Accept,
        MandatoryFailure,
        FallbackToManual,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum FetchRead {
        Append,
        Complete,
        TooLarge,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum FetchResponse {
        Read,
        CompleteError,
        RejectStatus,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum RedirectDecision {
        Allow,
        UnsafeFile,
        Disallowed,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum Bom {
        None,
        Utf16Be,
        Utf16Le,
        Utf8,
    }
    struct ErrorDecision {
        direct: bool,
        mandatory: bool,
        reset_config: bool,
        stop_after_log: bool,
    }
    struct PollDelay {
        seconds: i64,
        use_timer: bool,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum PollAction {
        None,
        StartTimer,
        StartPoll,
    }
    extern "Rust" {
        type FetchState;
        fn new_fetch_state() -> Box<FetchState>;
        fn fetch_begin(self: &mut FetchState) -> u64;
        fn fetch_invalidate_timeout(self: &mut FetchState);
        fn fetch_reset(self: &mut FetchState);
        fn fetch_error(self: &FetchState) -> i32;
        fn fetch_set_error(self: &mut FetchState, error: i32);
        fn fetch_complete_network(self: &mut FetchState, error: i32);
        fn fetch_read(self: &mut FetchState, count: i32, maximum: usize) -> FetchRead;
        fn fetch_matches_timeout(self: &FetchState, id: u64) -> bool;
        fn fetch_response(error: i32, http: bool, status: i32) -> FetchResponse;
        fn fetch_redirect(is_file: bool, allowed: bool) -> RedirectDecision;
        fn fetch_bom(bytes: &[u8]) -> Bom;
        fn fetch_pac_mime(mime: &[u8]) -> bool;
        fn init_result_action(success: bool, mandatory: bool) -> InitResultAction;
        type UpdateState;
        fn new_update_state(dynamic_only: bool, pac_ready: bool) -> Box<UpdateState>;
        fn update_step(self: &mut UpdateState, ready: bool) -> UpdateAction;
        fn new_sync_state(ready: bool, bypass_override: bool) -> SyncState;
        fn sync_step(state: &mut SyncState, yes: bool) -> SyncAction;
        fn schedule_runtime_retry(enabled: bool, script_failed: bool) -> bool;
        fn error_decision(
            aborted: bool,
            terminated: bool,
            destroying: bool,
            has_config: bool,
            mandatory: bool,
        ) -> ErrorDecision;
        type InitState;
        fn new_init_state() -> Box<InitState>;
        fn init_begin(self: &mut InitState, skip_decider: bool);
        fn init_advance(self: &mut InitState, success: bool) -> InitAction;
        fn init_pending(self: &InitState) -> bool;
        fn init_downloading(self: &InitState) -> bool;
        type PollState;
        fn new_poll_state() -> Box<PollState>;
        fn poll_schedule(
            self: &PollState,
            use_timer: bool,
            activity: bool,
            elapsed: bool,
        ) -> PollAction;
        fn poll_started(self: &mut PollState);
        fn poll_completed(self: &mut PollState, changed: bool) -> bool;
        fn default_poll_delay(
            error: i32,
            current_seconds: i64,
            current_negative: bool,
        ) -> PollDelay;
        fn script_changed(
            last_error: i32,
            error: i32,
            equal_data: bool,
            equal_source: bool,
        ) -> bool;

        type RetryState;
        fn new_retry_state() -> Box<RetryState>;
        // -1 means this resolver load has already scheduled a retry.
        fn retry_failure(self: &mut RetryState) -> i64;
        fn retry_timer_fired(self: &mut RetryState);
        fn retry_reset(self: &mut RetryState);
        fn retry_failed_this_load(self: &RetryState) -> bool;
    }
}
use ffi::{
    Bom, ErrorDecision, FetchRead, FetchResponse, InitAction, InitResultAction, PollAction,
    PollDelay, RedirectDecision, SyncAction, SyncPhase, SyncState, UpdateAction,
};

pub struct FetchState {
    next_id: u64,
    current_id: u64,
    error: i32,
    bytes: usize,
}
fn new_fetch_state() -> Box<FetchState> {
    Box::new(FetchState { next_id: 0, current_id: 0, error: 0, bytes: 0 })
}
impl FetchState {
    fn fetch_begin(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        self.current_id = self.next_id;
        self.bytes = 0;
        self.current_id
    }
    fn fetch_invalidate_timeout(&mut self) {
        self.current_id = 0;
    }
    fn fetch_reset(&mut self) {
        self.current_id = 0;
        self.error = 0;
        self.bytes = 0;
    }
    fn fetch_error(&self) -> i32 {
        self.error
    }
    fn fetch_set_error(&mut self, error: i32) {
        self.error = error;
    }
    fn fetch_complete_network(&mut self, error: i32) {
        if self.error == 0 && error != 0 {
            self.error = error;
        }
    }
    fn fetch_read(&mut self, count: i32, maximum: usize) -> FetchRead {
        if count <= 0 {
            return FetchRead::Complete;
        }
        match self.bytes.checked_add(count as usize) {
            Some(total) if total <= maximum => {
                self.bytes = total;
                FetchRead::Append
            }
            _ => FetchRead::TooLarge,
        }
    }
    fn fetch_matches_timeout(&self, id: u64) -> bool {
        self.current_id == id
    }
}
fn fetch_response(error: i32, http: bool, status: i32) -> FetchResponse {
    if error != 0 {
        FetchResponse::CompleteError
    } else if http && status != 200 {
        FetchResponse::RejectStatus
    } else {
        FetchResponse::Read
    }
}
fn fetch_redirect(is_file: bool, allowed: bool) -> RedirectDecision {
    if is_file {
        RedirectDecision::UnsafeFile
    } else if !allowed {
        RedirectDecision::Disallowed
    } else {
        RedirectDecision::Allow
    }
}
fn fetch_bom(bytes: &[u8]) -> Bom {
    if bytes.starts_with(&[0xfe, 0xff]) {
        Bom::Utf16Be
    } else if bytes.starts_with(&[0xff, 0xfe]) {
        Bom::Utf16Le
    } else if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        Bom::Utf8
    } else {
        Bom::None
    }
}
fn fetch_pac_mime(mime: &[u8]) -> bool {
    mime.eq_ignore_ascii_case(b"application/x-ns-proxy-autoconfig")
        || mime.eq_ignore_ascii_case(b"application/x-javascript-config")
}

fn init_result_action(success: bool, mandatory: bool) -> InitResultAction {
    if success {
        InitResultAction::Accept
    } else if mandatory {
        InitResultAction::MandatoryFailure
    } else {
        InitResultAction::FallbackToManual
    }
}

#[derive(Clone, Copy)]
enum UpdatePhase {
    Start,
    Updated,
    Cancelled,
    Done,
}
pub struct UpdateState {
    phase: UpdatePhase,
    dynamic_only: bool,
    pac_ready: bool,
}
fn new_update_state(dynamic_only: bool, pac_ready: bool) -> Box<UpdateState> {
    Box::new(UpdateState { phase: UpdatePhase::Start, dynamic_only, pac_ready })
}
impl UpdateState {
    fn update_step(&mut self, ready: bool) -> UpdateAction {
        match self.phase {
            UpdatePhase::Start if !self.dynamic_only => {
                self.phase = UpdatePhase::Done;
                UpdateAction::Reinitialize
            }
            UpdatePhase::Start if !self.pac_ready => {
                self.phase = UpdatePhase::Done;
                UpdateAction::WaitPac
            }
            UpdatePhase::Start => {
                self.phase = UpdatePhase::Updated;
                UpdateAction::UpdateDynamic
            }
            UpdatePhase::Updated => {
                self.phase = UpdatePhase::Cancelled;
                UpdateAction::CancelJobs
            }
            UpdatePhase::Cancelled => {
                self.phase = UpdatePhase::Done;
                if ready {
                    UpdateAction::Resume
                } else {
                    UpdateAction::Done
                }
            }
            UpdatePhase::Done => UpdateAction::Done,
        }
    }
}

// Native code supplies one result at a time, keeping priority and side-effect
// order (including NetLog) identical to the synchronous service path.
fn new_sync_state(ready: bool, bypass_override: bool) -> SyncState {
    SyncState { phase: SyncPhase::Start, ready, bypass_override }
}
fn sync_step(state: &mut SyncState, yes: bool) -> SyncAction {
    state.sync_step(yes)
}
impl SyncState {
    fn sync_step(&mut self, yes: bool) -> SyncAction {
        match self.phase {
            SyncPhase::Start => {
                if !self.ready {
                    self.phase = SyncPhase::Done;
                    SyncAction::Pending
                } else if !self.bypass_override {
                    self.phase = SyncPhase::Override;
                    SyncAction::Override
                } else {
                    self.phase = SyncPhase::Dynamic;
                    SyncAction::Dynamic
                }
            }
            // yes means the override matched; native returns directly for that
            // match (possibly pending on DNS), so only no-match advances here.
            SyncPhase::Override => {
                self.phase = SyncPhase::Dynamic;
                SyncAction::Dynamic
            }
            SyncPhase::Dynamic => {
                self.phase = SyncPhase::Permanent;
                SyncAction::CheckPermanent
            }
            // yes means a permanent PAC error exists.
            SyncPhase::Permanent if yes => {
                self.phase = SyncPhase::Bypass;
                SyncAction::PermanentBypass
            }
            SyncPhase::Permanent => {
                self.phase = SyncPhase::Automatic;
                SyncAction::CheckAutomatic
            }
            SyncPhase::Bypass => {
                self.phase = SyncPhase::Done;
                if yes {
                    SyncAction::Success
                } else {
                    SyncAction::ReturnPermanent
                }
            }
            // yes means automatic settings are configured.
            SyncPhase::Automatic if yes => {
                self.phase = SyncPhase::Backoff;
                SyncAction::CheckBackoff
            }
            SyncPhase::Automatic => {
                self.phase = SyncPhase::Done;
                SyncAction::Manual
            }
            // yes means runtime backoff is active.
            SyncPhase::Backoff if yes => {
                self.phase = SyncPhase::Mandatory;
                SyncAction::CheckMandatory
            }
            SyncPhase::Backoff => {
                self.phase = SyncPhase::Done;
                SyncAction::Pending
            }
            SyncPhase::Mandatory => {
                self.phase = SyncPhase::Done;
                if yes {
                    SyncAction::Mandatory
                } else {
                    SyncAction::Direct
                }
            }
            SyncPhase::Done => SyncAction::Pending,
            _ => SyncAction::Pending,
        }
    }
}
fn schedule_runtime_retry(enabled: bool, script_failed: bool) -> bool {
    enabled && script_failed
}
fn error_decision(
    aborted: bool,
    terminated: bool,
    destroying: bool,
    has_config: bool,
    mandatory: bool,
) -> ErrorDecision {
    let stop = aborted && destroying && !has_config;
    ErrorDecision {
        direct: !stop && has_config && !mandatory,
        mandatory: stop || (has_config && mandatory),
        reset_config: !stop && terminated,
        stop_after_log: stop,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InitPhase {
    Idle,
    BeginDecide,
    WaitDecide,
    BeginCreate,
    WaitCreate,
}
pub struct InitState {
    phase: InitPhase,
}
fn new_init_state() -> Box<InitState> {
    Box::new(InitState { phase: InitPhase::Idle })
}
impl InitState {
    fn init_begin(&mut self, skip_decider: bool) {
        self.phase = if skip_decider { InitPhase::BeginCreate } else { InitPhase::BeginDecide };
    }
    fn init_advance(&mut self, success: bool) -> InitAction {
        match self.phase {
            InitPhase::Idle => InitAction::Done,
            InitPhase::BeginDecide => {
                self.phase = InitPhase::WaitDecide;
                InitAction::Decide
            }
            InitPhase::WaitDecide if success => {
                self.phase = InitPhase::WaitCreate;
                InitAction::CaptureAndCreate
            }
            InitPhase::WaitDecide => {
                self.phase = InitPhase::Idle;
                InitAction::Done
            }
            InitPhase::BeginCreate => {
                self.phase = InitPhase::WaitCreate;
                InitAction::Create
            }
            InitPhase::WaitCreate => {
                self.phase = InitPhase::Idle;
                InitAction::Finish
            }
        }
    }
    fn init_pending(&self) -> bool {
        self.phase != InitPhase::Idle
    }
    fn init_downloading(&self) -> bool {
        self.phase == InitPhase::WaitDecide
    }
}

// Native code owns the timer and cancellable decider. Rust owns the lifecycle
// decision, including the terminal notification phase where the decider remains
// alive until the asynchronously posted change notification destroys it.
pub struct PollState {
    active: bool,
    notifying: bool,
}
fn new_poll_state() -> Box<PollState> {
    Box::new(PollState { active: false, notifying: false })
}
impl PollState {
    fn poll_schedule(&self, use_timer: bool, activity: bool, elapsed: bool) -> PollAction {
        if use_timer {
            if activity {
                PollAction::None
            } else {
                PollAction::StartTimer
            }
        } else if activity && !self.active && !self.notifying && elapsed {
            PollAction::StartPoll
        } else {
            PollAction::None
        }
    }
    fn poll_started(&mut self) {
        self.active = true;
    }
    fn poll_completed(&mut self, changed: bool) -> bool {
        if changed {
            self.notifying = true;
            true
        } else {
            self.active = false;
            false
        }
    }
}
fn default_poll_delay(error: i32, current_seconds: i64, current_negative: bool) -> PollDelay {
    if error == 0 {
        return PollDelay { seconds: 12 * 60 * 60, use_timer: false };
    }
    if current_negative {
        return PollDelay { seconds: 8, use_timer: true };
    }
    PollDelay {
        seconds: match current_seconds {
            8 => 32,
            32 => 120,
            _ => 14400,
        },
        use_timer: false,
    }
}
fn script_changed(last_error: i32, error: i32, equal_data: bool, equal_source: bool) -> bool {
    if last_error != error {
        return true;
    }
    error == 0 && (!equal_data || !equal_source)
}

// Retry count saturates at the last interval: the observable delay stays at
// four hours even for arbitrarily many failures, without signed overflow.
pub struct RetryState {
    attempt: u8,
    failed: bool,
}
fn new_retry_state() -> Box<RetryState> {
    Box::new(RetryState { attempt: 0, failed: false })
}
impl RetryState {
    fn retry_failure(&mut self) -> i64 {
        if self.failed {
            return -1;
        }
        self.failed = true;
        let delay = [8, 32, 120, 14400][usize::from(self.attempt)];
        self.attempt = (self.attempt + 1).min(3);
        delay
    }
    fn retry_timer_fired(&mut self) {
        self.failed = false;
    }
    fn retry_reset(&mut self) {
        self.attempt = 0;
        self.failed = false;
    }
    fn retry_failed_this_load(&self) -> bool {
        self.failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fetch_lifecycle_size_error_precedence_and_stale_timers() {
        let mut f = new_fetch_state();
        let first = f.fetch_begin();
        assert!(f.fetch_matches_timeout(first));
        assert_eq!(f.fetch_read(0, 0), FetchRead::Complete);
        assert_eq!(f.fetch_read(-7, 0), FetchRead::Complete);
        assert_eq!(f.fetch_read(4, 8), FetchRead::Append);
        assert_eq!(f.fetch_read(4, 8), FetchRead::Append);
        assert_eq!(f.fetch_read(1, 8), FetchRead::TooLarge);
        f.fetch_set_error(-10);
        f.fetch_complete_network(-20);
        assert_eq!(f.fetch_error(), -10);
        f.fetch_reset();
        assert!(!f.fetch_matches_timeout(first));
        assert_eq!(f.fetch_error(), 0);
        let second = f.fetch_begin();
        assert_ne!(first, second);
        assert!(!f.fetch_matches_timeout(first));
        assert!(f.fetch_matches_timeout(second));
        assert_eq!(f.fetch_read(1, 0), FetchRead::TooLarge);
        f.fetch_complete_network(-20);
        assert_eq!(f.fetch_error(), -20);
        f.fetch_complete_network(0);
        assert_eq!(f.fetch_error(), -20);
    }
    #[test]
    fn fetch_response_redirect_mime_and_bom_edges() {
        assert_eq!(fetch_response(-7, true, 200), FetchResponse::CompleteError);
        assert_eq!(fetch_response(0, true, 201), FetchResponse::RejectStatus);
        assert_eq!(fetch_response(0, true, 200), FetchResponse::Read);
        assert_eq!(fetch_response(0, false, 500), FetchResponse::Read);
        assert_eq!(fetch_redirect(true, false), RedirectDecision::UnsafeFile);
        assert_eq!(fetch_redirect(false, false), RedirectDecision::Disallowed);
        assert_eq!(fetch_redirect(false, true), RedirectDecision::Allow);
        assert!(fetch_pac_mime(b"Application/X-JavaScript-Config"));
        assert!(fetch_pac_mime(b"APPLICATION/X-NS-PROXY-AUTOCONFIG"));
        assert!(!fetch_pac_mime(b"application/x-javascript-config; charset=utf-8"));
        assert!(!fetch_pac_mime(&[0xff]));
        assert_eq!(fetch_bom(&[0xfe, 0xff, 1]), Bom::Utf16Be);
        assert_eq!(fetch_bom(&[0xff, 0xfe, 1]), Bom::Utf16Le);
        assert_eq!(fetch_bom(&[0xef, 0xbb, 0xbf]), Bom::Utf8);
        assert_eq!(fetch_bom(&[0xef, 0xbb]), Bom::None);
        assert_eq!(fetch_bom(&[]), Bom::None);
    }
    #[test]
    fn init_failure_uses_mandatory_or_manual_fallback() {
        assert_eq!(init_result_action(true, true), InitResultAction::Accept);
        assert_eq!(init_result_action(true, false), InitResultAction::Accept);
        assert_eq!(init_result_action(false, true), InitResultAction::MandatoryFailure);
        assert_eq!(init_result_action(false, false), InitResultAction::FallbackToManual);
    }
    #[test]
    fn dynamic_updates_cancel_before_resuming_and_wait_for_pac() {
        let mut u = new_update_state(false, false);
        assert_eq!(u.update_step(false), UpdateAction::Reinitialize);
        assert_eq!(u.update_step(true), UpdateAction::Done);
        let mut u = new_update_state(true, false);
        assert_eq!(u.update_step(true), UpdateAction::WaitPac);
        for ready in [false, true] {
            let mut u = new_update_state(true, true);
            assert_eq!(u.update_step(false), UpdateAction::UpdateDynamic);
            assert_eq!(u.update_step(false), UpdateAction::CancelJobs);
            assert_eq!(u.update_step(ready), if ready { UpdateAction::Resume } else { UpdateAction::Done });
            assert_eq!(u.update_step(true), UpdateAction::Done);
        }
    }
    #[test]
    fn synchronous_resolution_preserves_priority_and_fallbacks() {
        let mut s = new_sync_state(false, false);
        assert_eq!(s.sync_step(false), SyncAction::Pending);
        let mut s = new_sync_state(true, false);
        assert_eq!(s.sync_step(false), SyncAction::Override);
        assert_eq!(s.sync_step(false), SyncAction::Dynamic);
        assert_eq!(s.sync_step(false), SyncAction::CheckPermanent);
        assert_eq!(s.sync_step(true), SyncAction::PermanentBypass);
        assert_eq!(s.sync_step(true), SyncAction::Success);
        let mut s = new_sync_state(true, true);
        assert_eq!(s.sync_step(false), SyncAction::Dynamic);
        assert_eq!(s.sync_step(false), SyncAction::CheckPermanent);
        assert_eq!(s.sync_step(true), SyncAction::PermanentBypass);
        assert_eq!(s.sync_step(false), SyncAction::ReturnPermanent);
        for (auto, backoff, mandatory, expected) in [
            (false, false, false, SyncAction::Manual),
            (true, false, false, SyncAction::Pending),
            (true, true, false, SyncAction::Direct),
            (true, true, true, SyncAction::Mandatory),
        ] {
            let mut s = new_sync_state(true, true);
            assert_eq!(s.sync_step(false), SyncAction::Dynamic);
            assert_eq!(s.sync_step(false), SyncAction::CheckPermanent);
            assert_eq!(s.sync_step(false), SyncAction::CheckAutomatic);
            let mut action = s.sync_step(auto);
            if auto {
                assert_eq!(action, SyncAction::CheckBackoff);
                action = s.sync_step(backoff);
            }
            if auto && backoff {
                assert_eq!(action, SyncAction::CheckMandatory);
                action = s.sync_step(mandatory);
            }
            assert_eq!(action, expected);
        }
    }
    #[test]
    fn error_processing_preserves_teardown_and_reset_precedence() {
        for has_config in [false, true] {
            for mandatory in [false, true] {
                for destroying in [false, true] {
                    for aborted in [false, true] {
                        for terminated in [false, true] {
                            let d = error_decision(
                                aborted, terminated, destroying, has_config, mandatory,
                            );
                            let stop = aborted && destroying && !has_config;
                            assert_eq!(d.stop_after_log, stop);
                            assert_eq!(d.direct, !stop && has_config && !mandatory);
                            assert_eq!(d.mandatory, stop || (has_config && mandatory));
                            assert_eq!(d.reset_config, !stop && terminated);
                        }
                    }
                }
            }
        }
        assert!(schedule_runtime_retry(true, true));
        assert!(!schedule_runtime_retry(false, true));
        assert!(!schedule_runtime_retry(true, false));
    }
    #[test]
    fn init_handles_sync_async_and_errors() {
        let mut i = new_init_state();
        i.init_begin(false);
        assert_eq!(i.init_advance(true), InitAction::Decide);
        assert!(i.init_downloading());
        assert_eq!(i.init_advance(true), InitAction::CaptureAndCreate);
        assert!(!i.init_downloading());
        assert_eq!(i.init_advance(false), InitAction::Finish);
        assert!(!i.init_pending());
        i.init_begin(false);
        assert_eq!(i.init_advance(true), InitAction::Decide);
        assert_eq!(i.init_advance(false), InitAction::Done);
        assert!(!i.init_pending());
        i.init_begin(true);
        assert_eq!(i.init_advance(true), InitAction::Create);
        assert_eq!(i.init_advance(true), InitAction::Finish);
    }
    #[test]
    fn poll_policy_matches_edges_and_success() {
        assert_eq!(default_poll_delay(-1, 0, true).seconds, 8);
        assert!(default_poll_delay(-1, 0, true).use_timer);
        for (from, to) in [(8, 32), (32, 120), (120, 14400), (0, 14400)] {
            let d = default_poll_delay(-1, from, false);
            assert_eq!(d.seconds, to);
            assert!(!d.use_timer);
        }
        assert_eq!(default_poll_delay(0, -1, true).seconds, 43200);
    }
    #[test]
    fn polling_handles_activity_inflight_and_notification() {
        let mut p = new_poll_state();
        assert_eq!(p.poll_schedule(true, false, false), PollAction::StartTimer);
        assert_eq!(p.poll_schedule(true, true, true), PollAction::None);
        assert_eq!(p.poll_schedule(false, true, false), PollAction::None);
        assert_eq!(p.poll_schedule(false, true, true), PollAction::StartPoll);
        p.poll_started();
        assert_eq!(p.poll_schedule(false, true, true), PollAction::None);
        assert!(!p.poll_completed(false));
        assert_eq!(p.poll_schedule(false, true, true), PollAction::StartPoll);
        p.poll_started();
        assert!(p.poll_completed(true));
        assert_eq!(p.poll_schedule(false, true, true), PollAction::None);
    }
    #[test]
    fn error_comparison_does_not_depend_on_script_after_failure() {
        assert!(!script_changed(-1, -1, false, false));
        assert!(script_changed(-1, -2, true, true));
        assert!(script_changed(0, 0, false, true));
        assert!(script_changed(0, 0, true, false));
        assert!(!script_changed(0, 0, true, true));
    }
    #[test]
    fn retry_suppresses_duplicate_failure_and_resets() {
        let mut r = new_retry_state();
        for expected in [8, 32, 120, 14400, 14400, 14400] {
            assert_eq!(r.retry_failure(), expected);
            assert!(r.retry_failed_this_load());
            assert_eq!(r.retry_failure(), -1);
            r.retry_timer_fired();
        }
        r.retry_reset();
        assert!(!r.retry_failed_this_load());
        assert_eq!(r.retry_failure(), 8);
    }
}
