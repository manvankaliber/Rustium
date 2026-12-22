// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::request_lifecycle")]
mod ffi {
    enum BeforeRequestAction {
        Error,
        Redirect,
        Start,
    }

    enum ReferrerAction {
        Keep,
        Clear,
        ConsultDelegate,
    }

    enum ReadAction {
        Pending,
        Complete,
        Data,
    }

    enum AsyncReadAction {
        CompleteWithRequestError,
        Complete,
        Data,
    }

    enum RedirectAction {
        Ignore,
        Defer,
        Follow,
    }

    enum ResponseAction {
        AlreadyCompleted,
        NotifyNetworkDelegate,
        Complete,
    }

    struct Cancellation {
        replace_ssl_info: bool,
        log_event: bool,
        log_error: i32,
    }

    struct BlockingTimes {
        proxy_start: i64,
        proxy_end: i64,
        headers_start: i64,
        final_headers_start: i64,
        dns_start: i64,
        dns_end: i64,
        connect_start: i64,
        connect_end: i64,
        ssl_start: i64,
        ssl_end: i64,
    }

    extern "Rust" {
        fn before_request_action(error: i32, has_redirect: bool) -> BeforeRequestAction;
        fn begin_job(pending: &mut bool, redirecting: &mut bool);
        fn validate_referrer(matches_policy: bool, has_delegate: bool) -> ReferrerAction;
        fn failed(status: i32) -> bool;
        fn logged_error(error: i32) -> i32;
        fn cancel_request(status: &mut i32, error: i32, completed: bool) -> Cancellation;
        fn synchronous_read_action(result: i32) -> ReadAction;
        fn asynchronous_read_action(result: i32) -> AsyncReadAction;
        fn redirect_action(status: i32, defer: bool) -> RedirectAction;
        fn response_action(error: i32, completed: bool) -> ResponseAction;
        fn prepare_restart(status: &mut i32, pending: &mut bool);
        fn begin_completion(completed: bool, pending: &mut bool, redirecting: &mut bool) -> bool;
        fn check_redirect_origin(load_flags: i32, dictionary_flags: i32) -> bool;
        fn should_save_upload_progress(saved_position: u64, has_upload: bool) -> bool;
        fn normalize_blocking_times(request_start: i64, times: &mut BlockingTimes);
    }
}

// Keep in sync with net/base/net_errors.h and net/base/net_error_list.h.
const OK: i32 = 0;
const ERR_IO_PENDING: i32 = -1;
const ERR_ABORTED: i32 = -3;

fn before_request_action(error: i32, has_redirect: bool) -> ffi::BeforeRequestAction {
    use ffi::BeforeRequestAction;
    if error != OK {
        BeforeRequestAction::Error
    } else if has_redirect {
        BeforeRequestAction::Redirect
    } else {
        BeforeRequestAction::Start
    }
}

fn begin_job(pending: &mut bool, redirecting: &mut bool) {
    *pending = true;
    *redirecting = false;
}

fn validate_referrer(matches_policy: bool, has_delegate: bool) -> ffi::ReferrerAction {
    use ffi::ReferrerAction;
    if matches_policy {
        ReferrerAction::Keep
    } else if has_delegate {
        ReferrerAction::ConsultDelegate
    } else {
        ReferrerAction::Clear
    }
}

fn failed(status: i32) -> bool {
    !matches!(status, OK | ERR_IO_PENDING)
}

fn logged_error(error: i32) -> i32 {
    // Normal teardown can cancel even a successful request.
    if error == ERR_ABORTED {
        OK
    } else {
        error
    }
}

fn cancel_request(status: &mut i32, error: i32, completed: bool) -> ffi::Cancellation {
    // Preserve the first failure and its SSL information.
    let replace_ssl_info = !failed(*status);
    if replace_ssl_info {
        *status = error;
    }
    ffi::Cancellation {
        replace_ssl_info,
        log_event: replace_ssl_info && !completed,
        log_error: logged_error(error),
    }
}

fn synchronous_read_action(result: i32) -> ffi::ReadAction {
    use ffi::ReadAction;
    match result {
        ERR_IO_PENDING => ReadAction::Pending,
        result if result <= 0 => ReadAction::Complete,
        _ => ReadAction::Data,
    }
}

fn asynchronous_read_action(result: i32) -> ffi::AsyncReadAction {
    use ffi::AsyncReadAction;
    match result {
        // The job sends -1 when the actual failure is in the request status.
        -1 => AsyncReadAction::CompleteWithRequestError,
        result if result <= 0 => AsyncReadAction::Complete,
        _ => AsyncReadAction::Data,
    }
}

fn redirect_action(status: i32, defer: bool) -> ffi::RedirectAction {
    use ffi::RedirectAction;
    if failed(status) {
        RedirectAction::Ignore
    } else if defer {
        RedirectAction::Defer
    } else {
        RedirectAction::Follow
    }
}

fn response_action(error: i32, completed: bool) -> ffi::ResponseAction {
    use ffi::ResponseAction;
    if completed {
        ResponseAction::AlreadyCompleted
    } else if error == OK {
        ResponseAction::NotifyNetworkDelegate
    } else {
        ResponseAction::Complete
    }
}

fn prepare_restart(status: &mut i32, pending: &mut bool) {
    *status = OK;
    *pending = false;
}

fn begin_completion(completed: bool, pending: &mut bool, redirecting: &mut bool) -> bool {
    if completed {
        return false;
    }
    *pending = false;
    *redirecting = false;
    true
}

fn check_redirect_origin(load_flags: i32, dictionary_flags: i32) -> bool {
    load_flags & dictionary_flags == dictionary_flags
}

fn should_save_upload_progress(saved_position: u64, has_upload: bool) -> bool {
    saved_position == 0 && has_upload
}

fn normalize_blocking_times(request_start: i64, times: &mut ffi::BlockingTimes) {
    // Proxy resolution can predate the request on a reused session. Connection
    // and header timings can also predate the phase in which this request
    // starts waiting for them.
    let block_on_connect = if times.proxy_start == 0 {
        request_start
    } else {
        clamp_pair(&mut times.proxy_start, &mut times.proxy_end, request_start);
        times.proxy_end
    };

    for tick in [&mut times.headers_start, &mut times.final_headers_start] {
        if *tick != 0 {
            *tick = (*tick).max(block_on_connect);
        }
    }
    clamp_pair(&mut times.dns_start, &mut times.dns_end, block_on_connect);
    clamp_pair(&mut times.connect_start, &mut times.connect_end, block_on_connect);
    clamp_pair(&mut times.ssl_start, &mut times.ssl_end, block_on_connect);
}

fn clamp_pair(start: &mut i64, end: &mut i64, earliest: i64) {
    if *start != 0 {
        *start = (*start).max(earliest);
        *end = (*end).max(earliest);
    }
}
