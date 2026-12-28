// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::response_cache")]
mod ffi {
    struct FreshnessDirectives {
        immutable: bool,
        must_revalidate: bool,
        // A missing numeric directive is represented by -1 microseconds.
        max_age_us: i64,
        stale_while_revalidate_us: i64,
    }

    struct OptionalTime {
        present: bool,
        // Microseconds since the Windows epoch, including the Time endpoints.
        micros: i64,
    }

    struct Lifetimes {
        freshness_us: i64,
        staleness_us: i64,
    }

    struct DirectiveLifetimes {
        lifetimes: Lifetimes,
        needs_dates: bool,
    }

    struct HeaderNameRange {
        start: usize,
        len: usize,
    }

    enum Validation {
        None,
        Asynchronous,
        Synchronous,
    }

    enum RequestCacheMode {
        Normal,
        Disable,
        Bypass,
        Validate,
    }

    extern "Rust" {
        fn request_cache_mode(
            if_unmodified_since: bool,
            if_match: bool,
            if_range: bool,
            cache_control: &[u8],
            pragma: &[u8],
        ) -> RequestCacheMode;
        fn validators_match(
            if_modified_since: &[u8],
            if_none_match: &[u8],
            has_last_modified: bool,
            last_modified: &[u8],
            has_etag: bool,
            etag: &[u8],
        ) -> bool;
        fn parse_cache_seconds(value: &[u8]) -> i64;
        fn parse_age_seconds(value: &[u8]) -> i64;
        fn is_cache_restriction(value: &[u8]) -> bool;
        fn update_freshness_directives(value: &[u8], directives: &mut FreshnessDirectives);
        fn next_non_cacheable_name(value: &[u8], offset: &mut usize) -> HeaderNameRange;
        fn is_expired_expires_value(value: &[u8]) -> bool;
        fn freshness_from_directives(
            directives: &FreshnessDirectives,
            pragma_no_cache: bool,
            immutable_enabled: bool,
        ) -> DirectiveLifetimes;
        fn uses_last_modified(response_code: i32, must_revalidate: bool) -> bool;
        fn freshness_from_dates(
            staleness_us: i64,
            date_us: i64,
            expires: OptionalTime,
            last_modified: OptionalTime,
            response_code: i32,
        ) -> Lifetimes;
        fn current_age(
            request_us: i64,
            response_us: i64,
            current_us: i64,
            date_us: i64,
            age_us: i64,
        ) -> i64;
        fn requires_validation(freshness_us: i64, staleness_us: i64, age_us: i64) -> Validation;
    }
}

use ffi::{
    DirectiveLifetimes, FreshnessDirectives, HeaderNameRange, Lifetimes, OptionalTime, Validation,
};
use std::ops::Range;

const MICROS_PER_SECOND: i64 = 1_000_000;
const NO_DELTA: i64 = -1;

fn request_cache_mode(
    if_unmodified_since: bool,
    if_match: bool,
    if_range: bool,
    cache_control: &[u8],
    pragma: &[u8],
) -> ffi::RequestCacheMode {
    use ffi::RequestCacheMode as Mode;
    if if_unmodified_since || if_match || if_range {
        return Mode::Disable;
    }

    // A forced fetch takes precedence over revalidation in any order.
    let mut mode = Mode::Normal;
    for directive in super::header_values(cache_control) {
        if directive.eq_ignore_ascii_case(b"no-cache") {
            return Mode::Bypass;
        }
        if directive.eq_ignore_ascii_case(b"max-age=0") {
            mode = Mode::Validate;
        }
    }
    if super::header_values(pragma).any(|value| value.eq_ignore_ascii_case(b"no-cache")) {
        return Mode::Bypass;
    }
    mode
}

fn validators_match(
    if_modified_since: &[u8],
    if_none_match: &[u8],
    has_last_modified: bool,
    last_modified: &[u8],
    has_etag: bool,
    etag: &[u8],
) -> bool {
    // Empty request validators are rejected on input. A missing response
    // field is allowed, but a present empty one must still compare exactly.
    (if_modified_since.is_empty() || !has_last_modified || if_modified_since == last_modified)
        && (if_none_match.is_empty() || !has_etag || if_none_match == etag)
}

fn trimmed_range(bytes: &[u8], is_space: impl Fn(u8) -> bool) -> Range<usize> {
    let start = bytes.iter().position(|&b| !is_space(b)).unwrap_or(bytes.len());
    let len = bytes[start..].iter().rposition(|&b| !is_space(b)).map_or(0, |i| i + 1);
    start..start + len
}

// Validate the full field even when its magnitude has already saturated.
fn parse_delta_seconds(bytes: &[u8], max_seconds: i64) -> i64 {
    if bytes.is_empty() {
        return NO_DELTA;
    }
    let mut seconds = 0i64;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return NO_DELTA;
        }
        seconds = seconds.saturating_mul(10).saturating_add(i64::from(byte - b'0'));
    }
    seconds.min(max_seconds) * MICROS_PER_SECOND
}

fn parse_cache_seconds(value: &[u8]) -> i64 {
    // Cache-Control permits ASCII spaces at the ends. Cap at the greatest
    // whole second in base::TimeDelta::FiniteMax(), reserving Max() for infinity.
    let max_seconds = (i64::MAX - 1) / MICROS_PER_SECOND;
    parse_delta_seconds(&value[trimmed_range(value, |b| b == b' ')], max_seconds)
}

fn parse_age_seconds(value: &[u8]) -> i64 {
    // Age is exactly 1*DIGIT. Chromium saturates valid overflow at uint32_t's max.
    parse_delta_seconds(value, i64::from(u32::MAX))
}

fn is_cache_restriction(value: &[u8]) -> bool {
    value.eq_ignore_ascii_case(b"no-cache") || value.eq_ignore_ascii_case(b"no-store")
}

fn strip_prefix_ignore_ascii_case<'a>(value: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    let (head, rest) = value.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(rest)
}

fn update_freshness_directives(value: &[u8], directives: &mut FreshnessDirectives) {
    if value.eq_ignore_ascii_case(b"immutable") {
        directives.immutable = true;
    } else if value.eq_ignore_ascii_case(b"must-revalidate") {
        directives.must_revalidate = true;
    } else if directives.max_age_us == NO_DELTA
        && let Some(seconds) = strip_prefix_ignore_ascii_case(value, b"max-age=")
    {
        directives.max_age_us = parse_cache_seconds(seconds);
    } else if directives.stale_while_revalidate_us == NO_DELTA
        && let Some(seconds) = strip_prefix_ignore_ascii_case(value, b"stale-while-revalidate=")
    {
        directives.stale_while_revalidate_us = parse_cache_seconds(seconds);
    }
}

// Field-specific no-cache uses a case-sensitive prefix and a closing quote.
// Return offsets into the original header value so the native set can own the
// lowercase names without an intermediate list or copy.
fn next_non_cacheable_name(value: &[u8], offset: &mut usize) -> HeaderNameRange {
    const PREFIX: &[u8] = b"no-cache=\"";
    if *offset == 0 {
        if value.len() <= PREFIX.len() || !value.starts_with(PREFIX) || !value.ends_with(b"\"") {
            return HeaderNameRange { start: 0, len: 0 };
        }
        *offset = PREFIX.len();
    }

    let end = value.len() - 1;
    while *offset < end {
        let item_start = *offset;
        let remaining = &value[item_start..end];
        let item_len = remaining.iter().position(|&b| b == b',').unwrap_or(remaining.len());
        *offset = item_start + item_len + 1;
        let name = trimmed_range(&remaining[..item_len], |b| matches!(b, b' ' | b'\t'));
        if !name.is_empty() {
            return HeaderNameRange { start: item_start + name.start, len: name.len() };
        }
    }
    HeaderNameRange { start: 0, len: 0 }
}

fn is_expired_expires_value(value: &[u8]) -> bool {
    // RFC 9111 section 5.3 treats Expires: 0 as already expired.
    value == b"0"
}

fn freshness_from_directives(
    directives: &FreshnessDirectives,
    pragma_no_cache: bool,
    immutable_enabled: bool,
) -> DirectiveLifetimes {
    // The feature-gated immutable directive overrides the legacy Pragma rule.
    if pragma_no_cache && !(directives.immutable && immutable_enabled) {
        return DirectiveLifetimes {
            lifetimes: Lifetimes { freshness_us: 0, staleness_us: 0 },
            needs_dates: false,
        };
    }

    // Must-revalidate overrides stale-while-revalidate. Max-age overrides Expires.
    let staleness_us =
        if directives.must_revalidate { 0 } else { directives.stale_while_revalidate_us.max(0) };
    DirectiveLifetimes {
        lifetimes: Lifetimes { freshness_us: directives.max_age_us.max(0), staleness_us },
        needs_dates: directives.max_age_us == NO_DELTA,
    }
}

fn uses_last_modified(response_code: i32, must_revalidate: bool) -> bool {
    // OK, Non-Authoritative Information, and Partial Content (RFC 2616 section 13.4).
    !must_revalidate && matches!(response_code, 200 | 203 | 206)
}

fn freshness_from_dates(
    staleness_us: i64,
    date_us: i64,
    expires: OptionalTime,
    last_modified: OptionalTime,
    response_code: i32,
) -> Lifetimes {
    if expires.present {
        let freshness_us = expires.micros.saturating_sub(date_us).max(0);
        return Lifetimes { freshness_us, staleness_us };
    }

    // The heuristic freshness lifetime is a tenth of the time since modification.
    if last_modified.present && last_modified.micros <= date_us {
        let freshness_us = date_us.saturating_sub(last_modified.micros) / 10;
        return Lifetimes { freshness_us, staleness_us };
    }

    // Multiple Choices, Moved Permanently, Permanent Redirect, and Gone.
    if matches!(response_code, 300 | 301 | 308 | 410) {
        return Lifetimes { freshness_us: i64::MAX, staleness_us: 0 };
    }
    Lifetimes { freshness_us: 0, staleness_us }
}

// Match base::TimeDelta::operator+: a right-hand infinity dominates, while
// two infinities of opposite signs are a CHECK failure. Other additions clamp.
fn add_deltas(lhs: i64, rhs: i64) -> i64 {
    if rhs == i64::MAX || rhs == i64::MIN {
        let opposite_infinity = if rhs == i64::MAX { i64::MIN } else { i64::MAX };
        assert_ne!(lhs, opposite_infinity);
        return rhs;
    }
    lhs.saturating_add(rhs)
}

// RFC 7234 section 4.2.3. Time subtraction clamps each intermediate delta.
fn current_age(
    request_us: i64,
    response_us: i64,
    current_us: i64,
    date_us: i64,
    age_us: i64,
) -> i64 {
    let apparent_age = response_us.saturating_sub(date_us).max(0);
    let response_delay = response_us.saturating_sub(request_us);
    let corrected_age = add_deltas(age_us, response_delay);
    let initial_age = apparent_age.max(corrected_age);
    let resident_time = current_us.saturating_sub(response_us);
    add_deltas(initial_age, resident_time)
}

// Fresh and stale-while-revalidate windows use strict upper bounds (RFC 5861).
fn requires_validation(freshness_us: i64, staleness_us: i64, age_us: i64) -> Validation {
    if freshness_us > age_us {
        Validation::None
    } else if add_deltas(freshness_us, staleness_us) > age_us {
        Validation::Asynchronous
    } else {
        Validation::Synchronous
    }
}
