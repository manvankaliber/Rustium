// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::network_isolation_policy")]
mod ffi {
    enum CookieCheck {
        kSkip,
        kReject,
        kFirstParty,
    }

    struct ConsistencyPlan {
        top_cookie: CookieCheck,
        valid: bool,
        check_origin_relation: bool,
        frame_cookie: CookieCheck,
    }

    enum PartialFrameSource {
        kEmpty,
        kTop,
        kOpaque,
    }

    enum RedirectAction {
        kKeep,
        kReplaceFrame,
        kReplaceBoth,
    }

    enum AnonymizationLayout {
        kReject,
        kEmpty,
        kEmptyWithPartition,
        kLegacySite,
        kSiteWithPartition,
    }

    struct AnonymizationValue {
        len: usize,
        site_is_string: bool,
        cross_site_is_bool: bool,
    }

    extern "Rust" {
        fn consistency_plan(
            request: i32,
            has_top: bool,
            has_frame: bool,
            has_nonce: bool,
            null_cookies: bool,
            http_cookies: bool,
            top_is_opaque: bool,
            frame_is_opaque: bool,
            ancestor: i64,
        ) -> ConsistencyPlan;
        fn normalize_ancestor(request: i32, ancestor: i64) -> i64;
        fn should_measure_origin_relation(ancestor: i64) -> bool;
        fn ancestor_allows_origin_relation(ancestor: i64, origin_relation: i64) -> bool;
        fn merge_ancestor_relation(ancestor: i64, origin_relation: i64) -> i64;
        fn partial_frame_source(empty: bool, is_cross_site: bool) -> PartialFrameSource;
        fn redirect_action(request: i32) -> RedirectAction;
        fn valid_isolation_key(has_top: bool, has_frame: bool, has_nonce: bool) -> bool;
        fn key_is_opaque(top_is_opaque: bool, frame_is_opaque: bool, has_nonce: bool) -> bool;
        fn format_cache_key(top: &[u8], frame: &[u8], partition: i32) -> Vec<u8>;
        fn project_cross_site(has_top: bool, has_frame: bool, sites_equal: bool) -> bool;
        fn anonymization_key_is_transient(
            has_top: bool,
            top_is_opaque: bool,
            has_nonce: bool,
        ) -> bool;
        fn anonymization_write_layout(
            has_top: bool,
            top_is_opaque: bool,
            has_nonce: bool,
            partition: i32,
        ) -> AnonymizationLayout;
        fn anonymization_read_layout(value: AnonymizationValue) -> AnonymizationLayout;
    }
}

use ffi::{
    AnonymizationLayout, AnonymizationValue, ConsistencyPlan, CookieCheck, PartialFrameSource,
    RedirectAction,
};

const MAIN_FRAME: i32 = 0;
const SUB_FRAME: i32 = 1;
const OTHER: i32 = 2;

const SAME_ORIGIN: i64 = 0;
const CROSS_SITE: i64 = 2;
const NO_RELATION: i64 = i32::MIN as i64 - 1;

const GENERAL_PARTITION: i32 = 0;

fn cookie_check(http_cookies: bool, opaque: bool) -> CookieCheck {
    match (http_cookies, opaque) {
        (false, _) => CookieCheck::kSkip,
        (true, true) => CookieCheck::kReject,
        (true, false) => CookieCheck::kFirstParty,
    }
}

fn consistency_plan(
    request: i32,
    has_top: bool,
    has_frame: bool,
    has_nonce: bool,
    null_cookies: bool,
    http_cookies: bool,
    top_is_opaque: bool,
    frame_is_opaque: bool,
    ancestor: i64,
) -> ConsistencyPlan {
    let mut plan = ConsistencyPlan {
        top_cookie: CookieCheck::kSkip,
        valid: false,
        check_origin_relation: false,
        frame_cookie: CookieCheck::kSkip,
    };
    if !has_top {
        plan.valid = request == OTHER && !has_frame && !has_nonce && null_cookies;
        return plan;
    }

    plan.top_cookie = cookie_check(http_cookies, top_is_opaque);
    if !has_frame {
        return plan;
    }

    plan.valid = request != MAIN_FRAME || ancestor == SAME_ORIGIN;
    // Subframe navigations can redirect to a first-party URL even if their
    // current frame is cross-site. Only subresources check the current frame.
    if request == OTHER {
        plan.check_origin_relation = should_measure_origin_relation(ancestor);
        plan.frame_cookie = cookie_check(http_cookies, frame_is_opaque);
    }
    plan
}

fn normalize_ancestor(request: i32, ancestor: i64) -> i64 {
    if request == MAIN_FRAME && ancestor == NO_RELATION {
        SAME_ORIGIN
    } else {
        ancestor
    }
}

fn should_measure_origin_relation(ancestor: i64) -> bool {
    ancestor != NO_RELATION && ancestor != CROSS_SITE
}

fn ancestor_allows_origin_relation(ancestor: i64, origin_relation: i64) -> bool {
    ancestor >= origin_relation
}

fn merge_ancestor_relation(ancestor: i64, origin_relation: i64) -> i64 {
    ancestor.max(origin_relation)
}

fn partial_frame_source(empty: bool, is_cross_site: bool) -> PartialFrameSource {
    match (empty, is_cross_site) {
        (true, _) => PartialFrameSource::kEmpty,
        (false, false) => PartialFrameSource::kTop,
        (false, true) => PartialFrameSource::kOpaque,
    }
}

fn redirect_action(request: i32) -> RedirectAction {
    match request {
        OTHER => RedirectAction::kKeep,
        SUB_FRAME => RedirectAction::kReplaceFrame,
        _ => RedirectAction::kReplaceBoth,
    }
}

fn valid_isolation_key(has_top: bool, has_frame: bool, has_nonce: bool) -> bool {
    has_top == has_frame && (has_top || !has_nonce)
}

fn key_is_opaque(top_is_opaque: bool, frame_is_opaque: bool, has_nonce: bool) -> bool {
    top_is_opaque || frame_is_opaque || has_nonce
}

fn format_cache_key(top: &[u8], frame: &[u8], partition: i32) -> Vec<u8> {
    let suffix = (partition != GENERAL_PARTITION).then(|| partition.to_string());
    let suffix_len = suffix.as_ref().map_or(0, |value| 1 + value.len());
    let mut key = Vec::with_capacity(top.len() + 1 + frame.len() + suffix_len);
    key.extend_from_slice(top);
    key.push(b' ');
    key.extend_from_slice(frame);
    if let Some(suffix) = suffix {
        key.push(b' ');
        key.extend_from_slice(suffix.as_bytes());
    }
    key
}

fn project_cross_site(has_top: bool, has_frame: bool, sites_equal: bool) -> bool {
    match (has_top, has_frame) {
        (false, false) => false,
        (true, true) => !sites_equal,
        _ => true,
    }
}

fn anonymization_key_is_transient(has_top: bool, top_is_opaque: bool, has_nonce: bool) -> bool {
    !has_top || top_is_opaque || has_nonce
}

fn anonymization_write_layout(
    has_top: bool,
    top_is_opaque: bool,
    has_nonce: bool,
    partition: i32,
) -> AnonymizationLayout {
    if !has_top {
        if partition == GENERAL_PARTITION {
            AnonymizationLayout::kEmpty
        } else {
            AnonymizationLayout::kEmptyWithPartition
        }
    } else if anonymization_key_is_transient(has_top, top_is_opaque, has_nonce) {
        AnonymizationLayout::kReject
    } else {
        AnonymizationLayout::kSiteWithPartition
    }
}

fn anonymization_read_layout(value: AnonymizationValue) -> AnonymizationLayout {
    match value.len {
        0 => AnonymizationLayout::kEmpty,
        1 => AnonymizationLayout::kEmptyWithPartition,
        // Continue accepting the legacy list without a partition field.
        2 if value.site_is_string && value.cross_site_is_bool => AnonymizationLayout::kLegacySite,
        3 if value.site_is_string && value.cross_site_is_bool => {
            AnonymizationLayout::kSiteWithPartition
        }
        _ => AnonymizationLayout::kReject,
    }
}
