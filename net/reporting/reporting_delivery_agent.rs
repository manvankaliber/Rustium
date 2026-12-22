// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::reporting_delivery_agent")]
mod ffi {
    enum GroupAction {
        Skip,
        DeferSourceFlush,
        FindEndpoint,
    }

    enum UploadAction {
        CompleteLocally,
        UploadWithoutCredentials,
        UploadWithCredentials,
    }

    struct Bucket {
        begin: usize,
        end: usize,
    }

    struct ReportDecision {
        body_size_kb: usize,
        include: bool,
        max_depth: i32,
    }

    struct UploadDisposition {
        success: bool,
        remove_endpoint: bool,
    }

    extern "Rust" {
        fn report_buckets(starts_group: &[u8]) -> Vec<Bucket>;
        fn group_action(
            origin_allowed: bool,
            pending: bool,
            is_source_flush: bool,
            has_source: bool,
        ) -> GroupAction;
        fn consider_report(
            body_size: usize,
            can_exclude_large_body: bool,
            max_body_size: usize,
            depth: i32,
            max_depth: i32,
        ) -> ReportDecision;
        fn upload_action(no_payload: bool, has_source: bool) -> UploadAction;
        fn upload_disposition(outcome: u8) -> UploadDisposition;
    }
}

fn report_buckets(starts_group: &[u8]) -> Vec<ffi::Bucket> {
    let mut buckets = Vec::new();
    if starts_group.is_empty() {
        return buckets;
    }

    let mut begin = 0;
    for (end, &new_group) in starts_group.iter().enumerate().skip(1) {
        if new_group != 0 {
            buckets.push(ffi::Bucket { begin, end });
            begin = end;
        }
    }
    buckets.push(ffi::Bucket { begin, end: starts_group.len() });
    buckets
}

fn group_action(
    origin_allowed: bool,
    pending: bool,
    is_source_flush: bool,
    has_source: bool,
) -> ffi::GroupAction {
    if !origin_allowed {
        ffi::GroupAction::Skip
    } else if !pending {
        ffi::GroupAction::FindEndpoint
    } else if is_source_flush && has_source {
        ffi::GroupAction::DeferSourceFlush
    } else {
        ffi::GroupAction::Skip
    }
}

fn consider_report(
    body_size: usize,
    can_exclude_large_body: bool,
    max_body_size: usize,
    depth: i32,
    max_depth: i32,
) -> ffi::ReportDecision {
    ffi::ReportDecision {
        body_size_kb: body_size / 1024,
        include: !can_exclude_large_body || body_size <= max_body_size,
        max_depth: max_depth.max(depth),
    }
}

fn upload_action(no_payload: bool, has_source: bool) -> ffi::UploadAction {
    if no_payload {
        ffi::UploadAction::CompleteLocally
    } else if has_source {
        ffi::UploadAction::UploadWithCredentials
    } else {
        ffi::UploadAction::UploadWithoutCredentials
    }
}

fn upload_disposition(outcome: u8) -> ffi::UploadDisposition {
    ffi::UploadDisposition { success: outcome == 0, remove_endpoint: outcome == 1 }
}
