// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Origin/alternative job races, protocol negotiation, preconnect demand and
//! stream reuse. The native owner is responsible for effectful observations,
//! stream ownership, task posting, and returning Chromium's diagnostic strings.

use super::{quic_error_brokenable, OK};
use ffi::Reuse;

#[cxx::bridge(namespace = "net::stream_pool")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Reuse {
        Keep,
        PeerClosed,
        DataReceived,
        ReturnedClosed,
        OldGeneration,
        Limit,
    }

    extern "Rust" {
        type JobRace;
        fn new_race() -> Box<JobRace>;
        fn launch_origin(self: &mut JobRace, alternative_started: bool) -> bool;
        fn report(self: &mut JobRace, origin: bool, result: i32, pending_stream: bool) -> bool;
        fn mark_alternative_broken(self: &JobRace) -> bool;
        fn try_alternative(enabled: bool, protocol: u8, allowed: u64) -> bool;
        fn allowed_protocols(expected: u8, allowed: u64, can_quic: bool) -> u64;
        fn negotiated_protocol_allowed(protocol: u8, allowed: u64) -> bool;
        fn needs_quic_preconnect(negotiated: u8, known_version: bool) -> bool;
        fn preconnect_need(target: usize, handed_out: usize, idle: usize) -> usize;
        fn idle_expired(elapsed: i64, used: bool, used_timeout: i64, unused_timeout: i64) -> bool;
        fn idle_reuse(used: bool, idle: bool, connected: bool) -> Reuse;
        fn returned_socket(
            idle: bool,
            connected: bool,
            original_generation: i64,
            generation: i64,
            group_full: bool,
            pool_full: bool,
        ) -> Reuse;
        fn select_idle(has_candidate: bool, used: bool) -> bool;
        fn group_finished(
            active: usize,
            has_manager: bool,
            alt_manager: bool,
            shutting_down: usize,
        ) -> bool;
    }
}

struct JobRace {
    origin: Option<i32>,
    alternative: Option<i32>,
}

fn new_race() -> Box<JobRace> {
    Box::new(JobRace { origin: None, alternative: None })
}

impl JobRace {
    // An alternative job can complete synchronously inside Start(). A success
    // then suppresses the origin attempt. A skipped alternative has no result
    // to wait for when the origin subsequently fails.
    fn launch_origin(&mut self, alternative_started: bool) -> bool {
        if !alternative_started {
            self.alternative = Some(OK);
            return true;
        }
        self.alternative != Some(OK)
    }

    fn report(&mut self, origin: bool, result: i32, pending_stream: bool) -> bool {
        if origin {
            self.origin = Some(result);
        } else {
            self.alternative = Some(result);
        }
        if result == OK {
            !pending_stream
        } else {
            self.origin.is_some() && self.alternative.is_some()
        }
    }

    fn mark_alternative_broken(&self) -> bool {
        self.alternative.is_some_and(quic_error_brokenable)
            && self.origin.is_none_or(|result| result == OK)
    }
}

// NextProto ordinals are checked against the native EnumSet bit masks.
const UNKNOWN: u8 = 0;
const HTTP11: u8 = 1;
const HTTP2: u8 = 2;
const QUIC: u8 = 3;
const ALL: u64 = (1 << HTTP11) | (1 << HTTP2) | (1 << QUIC);

fn protocol_bit(protocol: u8) -> u64 {
    1u64.checked_shl(u32::from(protocol)).unwrap_or_default()
}

fn try_alternative(enabled: bool, protocol: u8, allowed: u64) -> bool {
    enabled && protocol != UNKNOWN && allowed & protocol_bit(protocol) != 0
}

fn allowed_protocols(expected: u8, allowed: u64, can_quic: bool) -> u64 {
    let offered = if expected == UNKNOWN { ALL } else { protocol_bit(expected) };
    let mutual = offered & allowed;
    if can_quic {
        mutual
    } else {
        mutual & !(1 << QUIC)
    }
}

fn negotiated_protocol_allowed(protocol: u8, allowed: u64) -> bool {
    // Unknown is a wildcard for requests. A server that did not negotiate
    // HTTP/2 or HTTP/3 needs HTTP/1.x permission.
    let actual = if protocol == UNKNOWN { HTTP11 } else { protocol };
    allowed & protocol_bit(actual) != 0
}

fn needs_quic_preconnect(negotiated: u8, known_version: bool) -> bool {
    negotiated != QUIC && known_version
}

fn preconnect_need(target: usize, handed_out: usize, idle: usize) -> usize {
    target.saturating_sub(handed_out).saturating_sub(idle)
}

fn idle_expired(elapsed: i64, used: bool, used_timeout: i64, unused_timeout: i64) -> bool {
    elapsed >= if used { used_timeout } else { unused_timeout }
}

fn idle_reuse(used: bool, idle: bool, connected: bool) -> Reuse {
    if used && idle {
        Reuse::Keep
    } else if !connected {
        Reuse::PeerClosed
    } else if used {
        Reuse::DataReceived
    } else {
        Reuse::Keep
    }
}

fn returned_socket(
    idle: bool,
    connected: bool,
    original_generation: i64,
    generation: i64,
    group_full: bool,
    pool_full: bool,
) -> Reuse {
    if !idle {
        if connected {
            Reuse::DataReceived
        } else {
            Reuse::ReturnedClosed
        }
    } else if original_generation != generation {
        Reuse::OldGeneration
    } else if group_full || pool_full {
        Reuse::Limit
    } else {
        Reuse::Keep
    }
}

fn select_idle(has_candidate: bool, used: bool) -> bool {
    // Scan oldest to newest. Keep the oldest unused stream until the first
    // used stream, then prefer the newest used stream.
    !has_candidate || used
}

fn group_finished(
    active: usize,
    has_manager: bool,
    alt_manager: bool,
    shutting_down: usize,
) -> bool {
    active == 0 && !has_manager && !alt_manager && shutting_down == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::{ERR_CONNECTION_FAILED, ERR_NETWORK_CHANGED};

    #[test]
    fn completion_during_alternative_start_and_absent_alternative() {
        let mut race = new_race();
        assert!(race.report(false, OK, false));
        assert!(!race.launch_origin(true));
        assert!(!race.mark_alternative_broken());
        let mut race = new_race();
        assert!(race.launch_origin(false));
        assert!(race.report(true, ERR_CONNECTION_FAILED, false));
        assert!(!race.mark_alternative_broken());
    }

    #[test]
    fn simultaneous_success_and_mixed_failures() {
        for first_origin in [false, true] {
            let mut race = new_race();
            assert!(race.launch_origin(true));
            assert!(race.report(first_origin, OK, false));
            assert!(!race.report(!first_origin, OK, true));
            assert!(!race.mark_alternative_broken());
            let mut race = new_race();
            assert!(!race.report(first_origin, ERR_CONNECTION_FAILED, false));
            assert!(race.report(!first_origin, ERR_CONNECTION_FAILED, false));
            assert!(!race.mark_alternative_broken());
        }
        let mut race = new_race();
        assert!(!race.report(false, ERR_CONNECTION_FAILED, false));
        assert!(race.launch_origin(true));
        assert!(race.mark_alternative_broken());
        assert!(race.report(true, OK, false));
        assert!(race.mark_alternative_broken());
        let mut race = new_race();
        assert!(!race.report(false, ERR_NETWORK_CHANGED, false));
        assert!(race.report(true, OK, false));
        assert!(!race.mark_alternative_broken());
    }

    #[test]
    fn protocol_intersection_and_implicit_http11() {
        assert_eq!(allowed_protocols(UNKNOWN, u64::MAX, true), ALL);
        assert_eq!(allowed_protocols(UNKNOWN, ALL, false), 6);
        assert_eq!(allowed_protocols(HTTP2, ALL, false), 4);
        assert_eq!(allowed_protocols(QUIC, ALL, false), 0);
        assert_eq!(allowed_protocols(QUIC, 6, true), 0);
        assert!(!try_alternative(false, QUIC, ALL));
        assert!(!try_alternative(true, UNKNOWN, u64::MAX));
        assert!(try_alternative(true, HTTP2, ALL));
        assert!(!negotiated_protocol_allowed(UNKNOWN, 4));
        assert!(negotiated_protocol_allowed(UNKNOWN, 2));
        assert!(!negotiated_protocol_allowed(255, u64::MAX));
        assert!(!needs_quic_preconnect(QUIC, true));
        assert!(needs_quic_preconnect(HTTP2, true));
        assert!(!needs_quic_preconnect(HTTP11, false));
        assert_eq!(preconnect_need(5, 2, 1), 2);
        assert_eq!(preconnect_need(3, 2, 4), 0);
        assert_eq!(preconnect_need(0, usize::MAX, 1), 0);
    }

    #[test]
    fn timeout_equality_and_rejection_order() {
        assert!(idle_expired(5, false, 10, 5));
        assert!(!idle_expired(5, true, 10, 5));
        assert!(idle_expired(10, true, 10, 5));
        assert_eq!(idle_reuse(false, false, true), Reuse::Keep);
        assert_eq!(idle_reuse(true, true, false), Reuse::Keep);
        assert_eq!(idle_reuse(true, false, true), Reuse::DataReceived);
        assert_eq!(idle_reuse(false, false, false), Reuse::PeerClosed);
        assert_eq!(returned_socket(false, false, 1, 2, true, true), Reuse::ReturnedClosed);
        assert_eq!(returned_socket(false, true, 1, 2, true, true), Reuse::DataReceived);
        assert_eq!(returned_socket(true, false, 1, 2, true, true), Reuse::OldGeneration);
        assert_eq!(returned_socket(true, false, 2, 2, true, false), Reuse::Limit);
        assert_eq!(returned_socket(true, false, 2, 2, false, true), Reuse::Limit);
        assert_eq!(returned_socket(true, false, 2, 2, false, false), Reuse::Keep);
        assert!(!group_finished(0, false, false, 1));
        assert!(group_finished(0, false, false, 0));
        for (used, expected) in [(vec![false, false], 0), (vec![true, false, true, false], 2)] {
            let mut candidate = None;
            for (i, flag) in used.into_iter().enumerate() {
                if select_idle(candidate.is_some(), flag) {
                    candidate = Some(i);
                }
            }
            assert_eq!(candidate, Some(expected));
        }
    }
}
