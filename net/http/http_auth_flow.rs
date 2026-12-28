// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! HTTP authentication orchestration. Native code owns handlers, credentials,
//! URL and cache resources, and effects; these stack states select actions.
#[cxx::bridge(namespace = "net::http_auth_flow")]
mod ffi {
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum Phase {
        Start,
        Chosen,
        Identity,
        IdentityDone,
        Explicit,
        Done,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum Action {
        Choose,
        CheckIdentity,
        SelectIdentity,
        MarkValid,
        CheckExplicit,
        Prompt,
        Disable,
        Done,
        Unsupported,
    }
    struct ChallengeFlow {
        phase: Phase,
        can_send: bool,
        tunnel: bool,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum IdentityPhase {
        Start,
        Cache,
        Default,
        Done,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum IdentityAction {
        UseUrl,
        LookupCache,
        UseCache,
        CheckDefault,
        UseDefault,
        Exhausted,
    }
    struct IdentityFlow {
        phase: IdentityPhase,
        can_use_url: bool,
    }
    struct ChallengeScan {
        matched: bool,
        accepted: bool,
    }
    struct Rank {
        have_best: bool,
        best_score: i32,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum ChallengeResult {
        Accept,
        Reject,
        Stale,
        Invalid,
        DifferentRealm,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum OldHandlerAction {
        Keep,
        DropAndEvict,
        RejectAndEvict,
        UpdateStale,
        DropKeepIdentity,
        DropAndEvictRealm,
        Unexpected,
    }
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum TokenAction {
        Propagate,
        DropAndEvict,
        DropAndDisable,
        CheckExplicit,
    }
    struct TokenCodes {
        invalid_handle: i32,
        invalid_credentials: i32,
        missing_credentials: i32,
        unsupported: i32,
        unexpected: i32,
        undocumented: i32,
        misconfigured: i32,
    }
    extern "Rust" {
        fn new_challenge_flow(can_send: bool, tunnel: bool) -> ChallengeFlow;
        fn challenge_step(flow: &mut ChallengeFlow, value: bool) -> Action;
        fn new_identity_flow(can_use_url: bool) -> IdentityFlow;
        fn identity_step(flow: &mut IdentityFlow, value: bool) -> IdentityAction;
        fn new_scan() -> ChallengeScan;
        fn scan_offer(scan: &mut ChallengeScan, same_scheme: bool) -> bool;
        fn scan_result(scan: &mut ChallengeScan, result: i32, invalid: i32) -> bool;
        fn rank_candidate(rank: &mut Rank, score: i32, disabled: bool) -> bool;
        fn old_handler_action(result: ChallengeResult, path_identity: bool) -> OldHandlerAction;
        fn token_action(result: i32, codes: TokenCodes) -> TokenAction;
    }
}
use ffi::{
    Action, ChallengeFlow, ChallengeResult, ChallengeScan, IdentityAction, IdentityFlow,
    IdentityPhase, OldHandlerAction, Phase, Rank, TokenAction, TokenCodes,
};

fn new_challenge_flow(can_send: bool, tunnel: bool) -> ChallengeFlow {
    ChallengeFlow { phase: Phase::Start, can_send, tunnel }
}
fn challenge_step(f: &mut ChallengeFlow, value: bool) -> Action {
    match f.phase {
        Phase::Start if value => {
            f.phase = Phase::Identity;
            Action::CheckIdentity
        }
        Phase::Start if f.can_send => {
            f.phase = Phase::Chosen;
            Action::Choose
        }
        Phase::Start => {
            f.phase = Phase::Done;
            if f.tunnel {
                Action::Unsupported
            } else {
                Action::Done
            }
        }
        Phase::Chosen if value => {
            f.phase = Phase::Identity;
            Action::CheckIdentity
        }
        Phase::Chosen => {
            f.phase = Phase::Done;
            if f.tunnel {
                Action::Unsupported
            } else {
                Action::Done
            }
        }
        Phase::Identity => {
            f.phase = Phase::IdentityDone;
            if value {
                Action::SelectIdentity
            } else {
                Action::MarkValid
            }
        }
        Phase::IdentityDone if value => {
            f.phase = Phase::Explicit;
            Action::CheckExplicit
        }
        Phase::IdentityDone => {
            f.phase = Phase::Done;
            Action::Done
        }
        Phase::Explicit if value => {
            f.phase = Phase::Done;
            Action::Prompt
        }
        Phase::Explicit => {
            f.phase = Phase::Start;
            Action::Disable
        }
        _ => Action::Done,
    }
}
fn new_identity_flow(can_use_url: bool) -> IdentityFlow {
    IdentityFlow { phase: IdentityPhase::Start, can_use_url }
}
fn identity_step(f: &mut IdentityFlow, value: bool) -> IdentityAction {
    match f.phase {
        IdentityPhase::Start if f.can_use_url => {
            f.phase = IdentityPhase::Done;
            IdentityAction::UseUrl
        }
        IdentityPhase::Start => {
            f.phase = IdentityPhase::Cache;
            IdentityAction::LookupCache
        }
        IdentityPhase::Cache if value => {
            f.phase = IdentityPhase::Done;
            IdentityAction::UseCache
        }
        IdentityPhase::Cache => {
            f.phase = IdentityPhase::Default;
            IdentityAction::CheckDefault
        }
        IdentityPhase::Default if value => {
            f.phase = IdentityPhase::Done;
            IdentityAction::UseDefault
        }
        _ => {
            f.phase = IdentityPhase::Done;
            IdentityAction::Exhausted
        }
    }
}
fn new_scan() -> ChallengeScan {
    ChallengeScan { matched: false, accepted: false }
}
fn scan_offer(scan: &mut ChallengeScan, same_scheme: bool) -> bool {
    scan.matched = same_scheme && !scan.accepted;
    scan.matched
}
fn scan_result(scan: &mut ChallengeScan, result: i32, invalid: i32) -> bool {
    if scan.matched && result != invalid {
        scan.accepted = true;
    }
    scan.matched = false;
    scan.accepted
}

fn rank_candidate(rank: &mut Rank, score: i32, disabled: bool) -> bool {
    if disabled || (rank.have_best && rank.best_score >= score) {
        return false;
    }
    rank.have_best = true;
    rank.best_score = score;
    true
}
fn old_handler_action(result: ChallengeResult, path_identity: bool) -> OldHandlerAction {
    match result {
        ChallengeResult::Accept => OldHandlerAction::Keep,
        ChallengeResult::Invalid => OldHandlerAction::DropAndEvict,
        ChallengeResult::Reject => OldHandlerAction::RejectAndEvict,
        ChallengeResult::Stale => OldHandlerAction::UpdateStale,
        ChallengeResult::DifferentRealm if path_identity => OldHandlerAction::DropKeepIdentity,
        ChallengeResult::DifferentRealm => OldHandlerAction::DropAndEvictRealm,
        _ => OldHandlerAction::Unexpected,
    }
}
fn token_action(result: i32, c: TokenCodes) -> TokenAction {
    if result == c.invalid_handle || result == c.invalid_credentials {
        TokenAction::DropAndEvict
    } else if result == c.missing_credentials {
        TokenAction::CheckExplicit
    } else if result == c.unsupported
        || result == c.unexpected
        || result == c.undocumented
        || result == c.misconfigured
    {
        TokenAction::DropAndDisable
    } else {
        TokenAction::Propagate
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn challenge(can_send: bool, tunnel: bool, handler: bool) -> (ChallengeFlow, Action) {
        let mut f = new_challenge_flow(can_send, tunnel);
        let action = challenge_step(&mut f, handler);
        (f, action)
    }
    #[test]
    fn challenge_can_retry_schemes_then_prompt_or_finish() {
        let (mut f, a) = challenge(true, true, false);
        assert_eq!(a, Action::Choose);
        assert_eq!(challenge_step(&mut f, true), Action::CheckIdentity);
        assert_eq!(challenge_step(&mut f, true), Action::SelectIdentity);
        assert_eq!(challenge_step(&mut f, true), Action::CheckExplicit);
        assert_eq!(challenge_step(&mut f, false), Action::Disable);
        assert_eq!(challenge_step(&mut f, false), Action::Choose);
        assert_eq!(challenge_step(&mut f, true), Action::CheckIdentity);
        assert_eq!(challenge_step(&mut f, true), Action::SelectIdentity);
        assert_eq!(challenge_step(&mut f, true), Action::CheckExplicit);
        assert_eq!(challenge_step(&mut f, true), Action::Prompt);
        assert_eq!(challenge_step(&mut f, true), Action::Done);
        let (mut f, a) = challenge(false, true, true);
        assert_eq!(a, Action::CheckIdentity);
        assert_eq!(challenge_step(&mut f, false), Action::MarkValid);
        assert_eq!(challenge_step(&mut f, false), Action::Done);
        assert_eq!(challenge(false, true, false).1, Action::Unsupported);
        assert_eq!(challenge(false, false, false).1, Action::Done);
        let (mut f, a) = challenge(true, true, false);
        assert_eq!(a, Action::Choose);
        assert_eq!(challenge_step(&mut f, false), Action::Unsupported);
    }
    #[test]
    fn url_cache_and_default_identity_order() {
        let mut f = new_identity_flow(true);
        assert_eq!(identity_step(&mut f, false), IdentityAction::UseUrl);
        let mut f = new_identity_flow(false);
        assert_eq!(identity_step(&mut f, false), IdentityAction::LookupCache);
        assert_eq!(identity_step(&mut f, true), IdentityAction::UseCache);
        for allowed in [false, true] {
            let mut f = new_identity_flow(false);
            assert_eq!(identity_step(&mut f, false), IdentityAction::LookupCache);
            assert_eq!(identity_step(&mut f, false), IdentityAction::CheckDefault);
            assert_eq!(identity_step(&mut f, allowed), if allowed { IdentityAction::UseDefault } else { IdentityAction::Exhausted });
        }
    }
    #[test]
    fn scan_skips_other_schemes_and_invalid_matching_challenges() {
        let mut s = new_scan();
        assert!(!scan_offer(&mut s, false));
        assert!(scan_offer(&mut s, true));
        assert!(!scan_result(&mut s, 3, 3));
        assert!(scan_offer(&mut s, true));
        assert!(scan_result(&mut s, 2, 3));
        assert!(!scan_offer(&mut s, true));
    }
    #[test]
    fn ranking_keeps_first_tie_and_never_promotes_disabled() {
        let mut rank = Rank { have_best: false, best_score: 0 };
        assert!(!rank_candidate(&mut rank, 100, true));
        assert!(rank_candidate(&mut rank, -7, false));
        assert!(!rank_candidate(&mut rank, -7, false));
        assert!(!rank_candidate(&mut rank, -8, false));
        assert!(!rank_candidate(&mut rank, 10, true));
        assert!(rank_candidate(&mut rank, 0, false));
        assert_eq!(rank.best_score, 0);
    }
    #[test]
    fn old_challenge_and_token_error_decisions() {
        assert_eq!(old_handler_action(ChallengeResult::Accept, false), OldHandlerAction::Keep);
        assert_eq!(old_handler_action(ChallengeResult::Reject, false), OldHandlerAction::RejectAndEvict);
        assert_eq!(old_handler_action(ChallengeResult::Invalid, false), OldHandlerAction::DropAndEvict);
        assert_eq!(old_handler_action(ChallengeResult::Stale, false), OldHandlerAction::UpdateStale);
        assert_eq!(old_handler_action(ChallengeResult::DifferentRealm, true), OldHandlerAction::DropKeepIdentity);
        assert_eq!(old_handler_action(ChallengeResult::DifferentRealm, false), OldHandlerAction::DropAndEvictRealm);
        let codes = || TokenCodes {
            invalid_handle: -1,
            invalid_credentials: -2,
            missing_credentials: -3,
            unsupported: -4,
            unexpected: -5,
            undocumented: -6,
            misconfigured: -7,
        };
        for code in [-1, -2] {
            assert_eq!(token_action(code, codes()), TokenAction::DropAndEvict);
        }
        assert_eq!(token_action(-3, codes()), TokenAction::CheckExplicit);
        for code in [-4, -5, -6, -7] {
            assert_eq!(token_action(code, codes()), TokenAction::DropAndDisable);
        }
        for code in [0, -8, 3] {
            assert_eq!(token_action(code, codes()), TokenAction::Propagate);
        }
    }
}
