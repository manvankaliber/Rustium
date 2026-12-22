// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::stream_job_policy")]
mod ffi {
    #[repr(u8)]
    enum JobRole {
        Untracked,
        Main,
        Alternative,
        DnsH3,
        WebSocketH3,
    }

    enum MainStart {
        Proceed,
        Block,
        CheckForReuse,
    }

    struct RaceState {
        has_main: bool,
        has_alternative: bool,
        has_dns: bool,
        has_websocket_h3: bool,
        dns_reuses_session: bool,
        alternative_reuses_session: bool,
        alternative_matches_dns: bool,
    }

    struct RacePlan {
        cancel_main_and_alternative: bool,
        cancel_dns: bool,
        main_start: MainStart,
    }

    struct UnboundJobPlan {
        cancel_main: bool,
        orphan_alternative: bool,
        orphan_dns: bool,
        cancel_websocket_h3: bool,
    }

    enum StreamFailureAction {
        CompleteOrphan,
        WaitForOtherJobs,
        BindFailedJob,
        ReportFailure,
    }

    enum ResumeTrigger {
        Unconditional,
        ConnectionPending,
        ConnectionError,
        DnsAlpnUnavailable,
    }

    struct MainResumePlan {
        unblock: bool,
        clear_delay: bool,
        initialization_failed: bool,
    }

    struct MainWaitState {
        has_main_job: bool,
        blocked: bool,
        resumed: bool,
        delay_us: i64,
        initialization_failed: bool,
    }

    enum MainWaitAction {
        Proceed,
        WaitForAlternate,
        WaitForTimer,
    }

    enum AdvertisedQuicState {
        Unknown,
        Broken,
        NotBroken,
    }

    struct AltSvcSelection {
        selected_index: usize,
        quic_state: AdvertisedQuicState,
        logged_broken: bool,
    }

    struct AltSvcRules {
        origin_port: i32,
        allow_user_ports: bool,
        allow_http2: bool,
    }

    enum AltSvcProbe {
        Skip,
        LogBroken,
        CheckQuic,
    }

    enum AlternativeFailure {
        Succeeded,
        DnsAlpnUnavailable,
        NetworkUnavailable,
        OriginNameNotResolved,
        Other,
    }

    enum BrokennessAction {
        Ignore,
        UntilDefaultNetworkChanges,
        MarkBroken,
    }

    extern "Rust" {
        fn prepare_job_race(state: RaceState) -> RacePlan;
        fn plan_unbound_jobs(
            winner: JobRole,
            has_alternative: bool,
            has_dns: bool,
            alternative_failed_on_default_network: bool,
            dns_failed_on_default_network: bool,
        ) -> UnboundJobPlan;
        fn plan_stream_failure(
            is_orphaned: bool,
            has_bound_job: bool,
            job_count: i32,
        ) -> StreamFailureAction;
        fn plan_main_job_resume(
            job: JobRole,
            trigger: ResumeTrigger,
            has_main: bool,
            has_alternative: bool,
        ) -> MainResumePlan;
        fn is_delayed_main_waiting_on_quic(
            job: JobRole,
            has_alternative: bool,
            state: MainWaitState,
        ) -> bool;
        fn main_job_wait_action(job: JobRole, blocked: bool, delay_us: i64) -> MainWaitAction;
        fn cap_main_job_delay(
            proposed_us: i64,
            max_us: i64,
            has_spdy_session: bool,
            delay_with_spdy_session: bool,
        ) -> i64;
        fn consider_alt_svc(
            selection: &mut AltSvcSelection,
            rules: AltSvcRules,
            index: usize,
            no_candidate: usize,
            is_quic: bool,
            is_broken: bool,
            port: u16,
        ) -> AltSvcProbe;
        fn consider_quic_destination(
            selection: &mut AltSvcSelection,
            index: usize,
            no_candidate: usize,
            reuses_session: bool,
            can_connect: bool,
        ) -> bool;
        fn plan_alternative_brokenness(
            failure: AlternativeFailure,
            main_succeeded: bool,
            failed_on_default_network: bool,
        ) -> BrokennessAction;
    }
}

use ffi::{
    AdvertisedQuicState, AltSvcProbe, AltSvcRules, AltSvcSelection, AlternativeFailure,
    BrokennessAction, JobRole, MainResumePlan, MainStart, MainWaitAction, MainWaitState, RacePlan,
    RaceState, ResumeTrigger, StreamFailureAction, UnboundJobPlan,
};

fn prepare_job_race(state: RaceState) -> RacePlan {
    // A reusable DNS-discovered session takes precedence. Otherwise a matching
    // or reusable advertised service makes the DNS job redundant.
    let cancel_dns = !state.dns_reuses_session
        && state.has_alternative
        && state.has_dns
        && (state.alternative_reuses_session || state.alternative_matches_dns);

    let main_start = if !state.has_main || state.dns_reuses_session {
        MainStart::Proceed
    } else if state.has_alternative || state.has_websocket_h3 {
        MainStart::Block
    } else if state.has_dns && !cancel_dns {
        // Let TCP proceed immediately if there is already a socket or H2
        // session to use. The controller checks these pools in that order.
        MainStart::CheckForReuse
    } else {
        MainStart::Proceed
    };

    RacePlan { cancel_main_and_alternative: state.dns_reuses_session, cancel_dns, main_start }
}

fn plan_unbound_jobs(
    winner: JobRole,
    has_alternative: bool,
    has_dns: bool,
    alternative_failed_on_default_network: bool,
    dns_failed_on_default_network: bool,
) -> UnboundJobPlan {
    // Let competitive alternative jobs finish in the background so their
    // results can be used to report brokenness. Keep TCP as the control when
    // we still need such a result or the winner failed on the default network.
    let cancel_main = match winner {
        JobRole::Alternative => !alternative_failed_on_default_network && !has_dns,
        JobRole::DnsH3 => !dns_failed_on_default_network && !has_alternative,
        JobRole::WebSocketH3 => true,
        _ => false,
    };
    UnboundJobPlan {
        cancel_main,
        orphan_alternative: has_alternative && matches!(winner, JobRole::Main | JobRole::DnsH3),
        orphan_dns: has_dns && matches!(winner, JobRole::Main | JobRole::Alternative),
        cancel_websocket_h3: winner == JobRole::Main,
    }
}

fn plan_stream_failure(
    is_orphaned: bool,
    has_bound_job: bool,
    job_count: i32,
) -> StreamFailureAction {
    if is_orphaned {
        StreamFailureAction::CompleteOrphan
    } else if has_bound_job {
        StreamFailureAction::ReportFailure
    } else if job_count >= 2 {
        StreamFailureAction::WaitForOtherJobs
    } else {
        StreamFailureAction::BindFailedJob
    }
}

fn gates_main_job(job: JobRole, has_alternative: bool) -> bool {
    job == JobRole::Alternative || (job == JobRole::DnsH3 && !has_alternative)
}

fn plan_main_job_resume(
    job: JobRole,
    trigger: ResumeTrigger,
    has_main: bool,
    has_alternative: bool,
) -> MainResumePlan {
    let gates_main = gates_main_job(job, has_alternative);
    // Initial failure is tracked even when the main job has already gone away.
    let initialization_failed = gates_main
        && matches!(trigger, ResumeTrigger::ConnectionError | ResumeTrigger::DnsAlpnUnavailable);
    MainResumePlan {
        unblock: has_main && (gates_main || job == JobRole::WebSocketH3),
        clear_delay: trigger == ResumeTrigger::Unconditional
            || (initialization_failed && trigger == ResumeTrigger::DnsAlpnUnavailable),
        initialization_failed,
    }
}

fn is_delayed_main_waiting_on_quic(
    job: JobRole,
    has_alternative: bool,
    state: MainWaitState,
) -> bool {
    // Initialization already accounted for the first failure if the attempt
    // never reached the in-flight handshake state.
    gates_main_job(job, has_alternative)
        && !state.initialization_failed
        && state.has_main_job
        && !state.blocked
        && !state.resumed
        && state.delay_us != 0
}

fn main_job_wait_action(job: JobRole, blocked: bool, delay_us: i64) -> MainWaitAction {
    if job != JobRole::Main {
        MainWaitAction::Proceed
    } else if blocked {
        MainWaitAction::WaitForAlternate
    } else if delay_us != 0 {
        MainWaitAction::WaitForTimer
    } else {
        MainWaitAction::Proceed
    }
}

fn cap_main_job_delay(
    proposed_us: i64,
    max_us: i64,
    has_spdy_session: bool,
    delay_with_spdy_session: bool,
) -> i64 {
    if has_spdy_session && !delay_with_spdy_session {
        0
    } else {
        proposed_us.min(max_us)
    }
}

fn consider_alt_svc(
    selection: &mut AltSvcSelection,
    rules: AltSvcRules,
    index: usize,
    no_candidate: usize,
    is_quic: bool,
    is_broken: bool,
    port: u16,
) -> AltSvcProbe {
    const UNRESTRICTED_PORT: u16 = 1024;
    if is_quic && selection.quic_state == AdvertisedQuicState::Unknown {
        selection.quic_state = AdvertisedQuicState::Broken;
    }
    if is_broken {
        if selection.logged_broken {
            return AltSvcProbe::Skip;
        }
        selection.logged_broken = true;
        return AltSvcProbe::LogBroken;
    }
    // Protect origins on restricted ports from advertisements that redirect
    // traffic to ports an unprivileged user can bind.
    if !rules.allow_user_ports
        && port >= UNRESTRICTED_PORT
        && rules.origin_port < i32::from(UNRESTRICTED_PORT)
    {
        return AltSvcProbe::Skip;
    }
    if is_quic {
        // Advertised brokenness is independent of whether the client supports
        // this service or is configured to connect to its destination.
        selection.quic_state = AdvertisedQuicState::NotBroken;
        return AltSvcProbe::CheckQuic;
    }
    if rules.allow_http2 && selection.selected_index == no_candidate {
        selection.selected_index = index;
    }
    AltSvcProbe::Skip
}

fn consider_quic_destination(
    selection: &mut AltSvcSelection,
    index: usize,
    no_candidate: usize,
    reuses_session: bool,
    can_connect: bool,
) -> bool {
    // A reusable session wins immediately. Otherwise the first usable service
    // wins, including any earlier HTTP/2 candidate.
    if reuses_session || (can_connect && selection.selected_index == no_candidate) {
        selection.selected_index = index;
    }
    reuses_session
}

fn plan_alternative_brokenness(
    failure: AlternativeFailure,
    main_succeeded: bool,
    failed_on_default_network: bool,
) -> BrokennessAction {
    if !main_succeeded {
        return BrokennessAction::Ignore;
    }
    match failure {
        AlternativeFailure::Succeeded if failed_on_default_network => {
            BrokennessAction::UntilDefaultNetworkChanges
        }
        AlternativeFailure::Other => BrokennessAction::MarkBroken,
        _ => BrokennessAction::Ignore,
    }
}
