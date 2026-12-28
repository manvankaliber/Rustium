// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::cache_transaction_policy")]
mod ffi {
    enum CacheMode {
        None = 0,
        Read = 3,
        Write = 4,
        ReadWrite = 7,
        Update = 5,
    }

    struct CacheModeSelection {
        mode: CacheMode,
        store_cache_key: bool,
        check_new_entry: bool,
        cache_miss: bool,
    }

    enum CacheAccess {
        PassThrough,
        Allow,
        RequireUpload,
        RequireUploadId,
    }

    enum RangeAction {
        Ignore,
        Parse,
        Reject,
    }

    struct RangeRequest {
        load_flags: i32,
        conflicting_headers: bool,
        action: RangeAction,
    }

    struct PrefetchReuse {
        bypass: bool,
        update_entry: bool,
        lift_restriction: bool,
    }

    enum Validation {
        None = 0,
        Asynchronous = 1,
        Synchronous = 2,
        CheckFreshness = 3,
    }

    enum ValidationAction {
        RestartIncomplete,
        ConnectHead,
        SendHead,
        CheckRange,
    }

    struct ValidationPlan {
        action: ValidationAction,
        skip_validation: bool,
        request_async_revalidation: bool,
    }

    struct RangeValidation {
        skip_validation: bool,
        truncated: bool,
        initial_validation: bool,
        check_range: bool,
        current_range_cached: bool,
        invalid_range: bool,
        first_chunk_of_full_request: bool,
        record_async_deadline: bool,
    }

    enum ReuseAction {
        Validate,
        Connect,
        UpdateAsyncDeadline,
    }

    struct ConditionalHeaders {
        send_etag: bool,
        send_last_modified: bool,
        if_range: bool,
    }

    enum PartialResponse {
        Accept,
        DoomInvalidRange,
        FixInvalidRange,
        IgnoreRange,
        CheckCachedRange,
        UseFullResponse,
        CheckNewRange,
        RejectRange,
    }

    enum ReceivedResponse {
        RangeNotSatisfiable,
        UpdateMetadata,
        ReplaceEntry,
        OverwriteResponse,
    }

    extern "Rust" {
        fn merge_load_flags(load_flags: i32, cache_disabled: bool, header_flags: i32) -> i32;
        fn range_request(
            flags: i32,
            method: &[u8],
            has_range: bool,
            external_validation: bool,
            invalid_validation_headers: bool,
        ) -> RangeRequest;
        fn cache_access(flags: i32, method: &[u8], has_backend: bool) -> CacheAccess;
        fn select_cache_mode(
            flags: i32,
            method: &[u8],
            pass_through: bool,
            has_cache_key: bool,
            external_validation: bool,
        ) -> CacheModeSelection;
        fn should_open_only(method: &[u8], mode: CacheMode) -> bool;
        fn prefetch_reuse(flags: i32, restricted: bool, unused: bool) -> PrefetchReuse;
        fn validation_before_freshness(
            flags: i32,
            method: &[u8],
            vary_mismatch: bool,
        ) -> Validation;
        fn plan_cache_validation(
            validation: Validation,
            flags: i32,
            method: &[u8],
            incomplete_body: bool,
            truncated: bool,
            using_no_vary_search: bool,
        ) -> ValidationPlan;
        fn reuse_after_range_check(input: RangeValidation) -> ReuseAction;
        fn conditional_headers(
            has_etag: bool,
            has_last_modified: bool,
            vary_mismatch: bool,
            uncached_range: bool,
            invalid_range: bool,
        ) -> ConditionalHeaders;
        fn partial_response(
            status: i32,
            invalid_range: bool,
            has_partial: bool,
            current_range_cached: bool,
            reading: bool,
            sparse: bool,
            truncated: bool,
        ) -> PartialResponse;
        fn received_response(
            mode: CacheMode,
            method: &[u8],
            status: i32,
            handling_206: bool,
        ) -> ReceivedResponse;
    }
}

use ffi::{
    CacheAccess, CacheMode, CacheModeSelection, ConditionalHeaders, PartialResponse, PrefetchReuse,
    RangeAction, RangeRequest, RangeValidation, ReceivedResponse, ReuseAction, Validation,
    ValidationAction, ValidationPlan,
};

const LOAD_VALIDATE_CACHE: i32 = 1 << 0;
const LOAD_BYPASS_CACHE: i32 = 1 << 1;
const LOAD_SKIP_CACHE_VALIDATION: i32 = 1 << 2;
const LOAD_ONLY_FROM_CACHE: i32 = 1 << 3;
const LOAD_DISABLE_CACHE: i32 = 1 << 4;
const LOAD_PREFETCH: i32 = 1 << 9;
const LOAD_SUPPORT_ASYNC_REVALIDATION: i32 = 1 << 13;
const LOAD_CAN_USE_RESTRICTED_PREFETCH_FOR_MAIN_FRAME: i32 = 1 << 15;

const HTTP_OK: i32 = 200;
const HTTP_PARTIAL_CONTENT: i32 = 206;
const HTTP_NOT_MODIFIED: i32 = 304;
const HTTP_REQUESTED_RANGE_NOT_SATISFIABLE: i32 = 416;

fn invalidates_cache(method: &[u8]) -> bool {
    matches!(method, b"PUT" | b"DELETE" | b"PATCH")
}

fn merge_load_flags(load_flags: i32, cache_disabled: bool, header_flags: i32) -> i32 {
    load_flags | header_flags | if cache_disabled { LOAD_DISABLE_CACHE } else { 0 }
}

fn range_request(
    mut flags: i32,
    method: &[u8],
    has_range: bool,
    external_validation: bool,
    invalid_validation_headers: bool,
) -> RangeRequest {
    let conflicting_headers = has_range && external_validation;
    if conflicting_headers || invalid_validation_headers {
        flags |= LOAD_DISABLE_CACHE;
    }
    let action = if !has_range || flags & LOAD_DISABLE_CACHE != 0 {
        RangeAction::Ignore
    } else if method == b"GET" {
        RangeAction::Parse
    } else {
        RangeAction::Reject
    };
    RangeRequest { load_flags: flags, conflicting_headers, action }
}

fn cache_access(flags: i32, method: &[u8], has_backend: bool) -> CacheAccess {
    if !has_backend || flags & LOAD_DISABLE_CACHE != 0 {
        return CacheAccess::PassThrough;
    }
    match method {
        b"GET" | b"HEAD" | b"DELETE" | b"PATCH" => CacheAccess::Allow,
        b"POST" => CacheAccess::RequireUploadId,
        b"PUT" => CacheAccess::RequireUpload,
        _ => CacheAccess::PassThrough,
    }
}

fn select_cache_mode(
    flags: i32,
    method: &[u8],
    pass_through: bool,
    has_cache_key: bool,
    external_validation: bool,
) -> CacheModeSelection {
    let only_from_cache = flags & LOAD_ONLY_FROM_CACHE != 0;
    let bypass = flags & LOAD_BYPASS_CACHE != 0;
    let store_cache_key = !pass_through && has_cache_key;
    let check_new_entry = store_cache_key && !only_from_cache && !bypass;
    let mut mode = if !store_cache_key || (only_from_cache && bypass) {
        CacheMode::None
    } else if external_validation {
        // An external validator can update metadata, but cannot read the body.
        if only_from_cache {
            CacheMode::None
        } else {
            CacheMode::Update
        }
    } else if only_from_cache {
        CacheMode::Read
    } else if bypass {
        CacheMode::Write
    } else {
        CacheMode::ReadWrite
    };

    // PUT, DELETE and PATCH only invalidate existing entries. HEAD cannot
    // create a cache entry from a network response.
    if (invalidates_cache(method) && !matches!(mode, CacheMode::ReadWrite | CacheMode::Write))
        || (method == b"HEAD" && mode == CacheMode::Write)
    {
        mode = CacheMode::None;
    }
    // Cache-only requests can only select Read or None.
    let cache_miss = only_from_cache && mode == CacheMode::None;
    CacheModeSelection { mode, store_cache_key, check_new_entry, cache_miss }
}

fn should_open_only(method: &[u8], mode: CacheMode) -> bool {
    invalidates_cache(method) || (method == b"HEAD" && mode == CacheMode::ReadWrite)
}

fn prefetch_reuse(flags: i32, restricted: bool, unused: bool) -> PrefetchReuse {
    let bypass = restricted && flags & LOAD_CAN_USE_RESTRICTED_PREFETCH_FOR_MAIN_FRAME == 0;
    PrefetchReuse {
        bypass,
        // Flip the stored bit on the first reuse or when prefetching an entry
        // that was previously used normally.
        update_entry: !bypass && unused != (flags & LOAD_PREFETCH != 0),
        lift_restriction: restricted && !bypass,
    }
}

fn validation_before_freshness(flags: i32, method: &[u8], vary_mismatch: bool) -> Validation {
    if vary_mismatch {
        Validation::Synchronous
    } else if flags & LOAD_SKIP_CACHE_VALIDATION != 0 {
        Validation::None
    } else if invalidates_cache(method) || flags & LOAD_VALIDATE_CACHE != 0 {
        Validation::Synchronous
    } else {
        Validation::CheckFreshness
    }
}

fn plan_cache_validation(
    validation: Validation,
    flags: i32,
    method: &[u8],
    incomplete_body: bool,
    truncated: bool,
    using_no_vary_search: bool,
) -> ValidationPlan {
    if using_no_vary_search && incomplete_body {
        return ValidationPlan {
            action: ValidationAction::RestartIncomplete,
            skip_validation: false,
            request_async_revalidation: false,
        };
    }

    // A truncated body requires a network response to find the missing data.
    let request_async_revalidation = !truncated
        && flags & LOAD_SUPPORT_ASYNC_REVALIDATION != 0
        && validation == Validation::Asynchronous;
    let skip_validation = validation == Validation::None || request_async_revalidation;
    let action = if method == b"HEAD" && incomplete_body {
        if skip_validation {
            ValidationAction::ConnectHead
        } else {
            ValidationAction::SendHead
        }
    } else {
        ValidationAction::CheckRange
    };
    ValidationPlan { action, skip_validation, request_async_revalidation }
}

fn reuse_after_range_check(input: RangeValidation) -> ReuseAction {
    let skip_validation =
        if input.truncated { !input.initial_validation } else { input.skip_validation };
    // Validate the first chunk of a sparse entry before serving a whole-file
    // request. Once the caller has the headers we cannot replace a stale body.
    let range_needs_validation = input.check_range
        && (!input.current_range_cached
            || input.invalid_range
            || input.first_chunk_of_full_request);
    if !skip_validation || range_needs_validation {
        ReuseAction::Validate
    } else if input.record_async_deadline {
        ReuseAction::UpdateAsyncDeadline
    } else {
        ReuseAction::Connect
    }
}

fn conditional_headers(
    has_etag: bool,
    has_last_modified: bool,
    vary_mismatch: bool,
    uncached_range: bool,
    invalid_range: bool,
) -> ConditionalHeaders {
    ConditionalHeaders {
        send_etag: has_etag,
        // A missing range uses only one validator, preferring the ETag.
        send_last_modified: has_last_modified && !(vary_mismatch || (uncached_range && has_etag)),
        if_range: uncached_range && !invalid_range,
    }
}

fn partial_response(
    status: i32,
    invalid_range: bool,
    has_partial: bool,
    current_range_cached: bool,
    reading: bool,
    sparse: bool,
    truncated: bool,
) -> PartialResponse {
    if invalid_range {
        return match status {
            HTTP_OK | HTTP_PARTIAL_CONTENT => PartialResponse::DoomInvalidRange,
            HTTP_NOT_MODIFIED => PartialResponse::FixInvalidRange,
            _ => PartialResponse::IgnoreRange,
        };
    }
    if !has_partial {
        return if status == HTTP_PARTIAL_CONTENT {
            PartialResponse::IgnoreRange
        } else {
            PartialResponse::Accept
        };
    }

    if current_range_cached {
        // If-None-Match: 206 means the resource has changed.
        return match status {
            HTTP_NOT_MODIFIED => PartialResponse::CheckCachedRange,
            HTTP_OK | HTTP_PARTIAL_CONTENT | HTTP_REQUESTED_RANGE_NOT_SATISFIABLE => {
                PartialResponse::RejectRange
            }
            _ => PartialResponse::IgnoreRange,
        };
    }

    // If-Range: 206 can fill an uncached range of the same resource.
    if status == HTTP_PARTIAL_CONTENT {
        return PartialResponse::CheckNewRange;
    }
    let may_store_full_response = status == HTTP_OK
        || (!truncated
            && !matches!(status, HTTP_NOT_MODIFIED | HTTP_REQUESTED_RANGE_NOT_SATISFIABLE));
    if !reading && !sparse && may_store_full_response {
        return PartialResponse::UseFullResponse;
    }

    if truncated || matches!(status, HTTP_OK | HTTP_REQUESTED_RANGE_NOT_SATISFIABLE) {
        PartialResponse::RejectRange
    } else {
        PartialResponse::IgnoreRange
    }
}

fn received_response(
    mode: CacheMode,
    method: &[u8],
    status: i32,
    handling_206: bool,
) -> ReceivedResponse {
    if status == HTTP_REQUESTED_RANGE_NOT_SATISFIABLE && matches!(method, b"GET" | b"POST") {
        ReceivedResponse::RangeNotSatisfiable
    } else if matches!(mode, CacheMode::ReadWrite | CacheMode::Update) {
        if status == HTTP_NOT_MODIFIED || handling_206 {
            ReceivedResponse::UpdateMetadata
        } else {
            ReceivedResponse::ReplaceEntry
        }
    } else {
        ReceivedResponse::OverwriteResponse
    }
}
