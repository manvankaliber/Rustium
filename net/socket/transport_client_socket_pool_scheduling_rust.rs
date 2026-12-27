// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

mod socket_pool_policy;
mod transport_pool;

// Each nibble is an eligible group's native RequestPriority in native GroupId
// map order. `previous` is -1 when no earlier batch has a winner. Returning
// -1 leaves that earlier winner untouched. No pointer crosses this boundary.
#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_stalled_select(packed: u64, count: u32, previous: i32) -> i32 {
    if count > 16 {
        return -1;
    }
    let mut best = previous;
    let mut selected = -1;
    for i in 0..count {
        let priority = ((packed >> (i * 4)) & 0xf) as i32;
        if priority > best {
            best = priority;
            selected = i as i32;
        }
    }
    selected
}

// Keep in sync with BackupTimerAction in the C++ scheduling bridge.
mod backup_timer {
    pub const INVALID: i32 = -1;
    pub const CHECK_ENABLED: i32 = 0;
    pub const CHECK_GROUP_EMPTY: i32 = 1;
    pub const CHECK_TIMER_RUNNING: i32 = 2;
    pub const CHECK_JOBS_EMPTY: i32 = 3;
    pub const CHECK_ESTABLISHED: i32 = 4;
    pub const CHECK_POOL_CAPPED: i32 = 5;
    pub const CHECK_GROUP_SLOT: i32 = 6;
    pub const CHECK_RESOLVING_HOST: i32 = 7;
    pub const CHECK_REQUESTS_EMPTY: i32 = 8;
    pub const STOP: i32 = 9;
    pub const ARM_TIMER: i32 = 10;
    pub const CREATE_JOB: i32 = 11;
    pub const NO_JOBS: i32 = 12;
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_backup_timer_step(check: i32, observed: bool) -> i32 {
    use backup_timer::*;

    match (check, observed) {
        (CHECK_ENABLED, true) => CHECK_GROUP_EMPTY,
        (CHECK_GROUP_EMPTY, true) => CHECK_TIMER_RUNNING,
        (CHECK_TIMER_RUNNING, false) => ARM_TIMER,
        (CHECK_JOBS_EMPTY, true) => NO_JOBS,
        (CHECK_JOBS_EMPTY, false) => CHECK_ESTABLISHED,
        (CHECK_ESTABLISHED, false) => CHECK_POOL_CAPPED,
        (CHECK_POOL_CAPPED, false) => CHECK_GROUP_SLOT,
        (CHECK_GROUP_SLOT, true) => CHECK_RESOLVING_HOST,
        (CHECK_RESOLVING_HOST, false) => CHECK_REQUESTS_EMPTY,
        (CHECK_POOL_CAPPED, true) | (CHECK_GROUP_SLOT, false) | (CHECK_RESOLVING_HOST, true) => {
            CHECK_TIMER_RUNNING
        }
        (CHECK_REQUESTS_EMPTY, false) => CREATE_JOB,
        (CHECK_ENABLED, false)
        | (CHECK_GROUP_EMPTY, false)
        | (CHECK_TIMER_RUNNING, true)
        | (CHECK_ESTABLISHED, true)
        | (CHECK_REQUESTS_EMPTY, true) => STOP,
        _ => INVALID,
    }
}

// Native net::Error values, checked by the C++ bridge.
const OK: i32 = 0;
const ERR_IO_PENDING: i32 = -1;

// Return the PreconnectAttemptAction discriminant.
#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_preconnect_attempt(result: i32) -> i32 {
    const CONTINUE: i32 = 0;
    const COUNT_PENDING: i32 = 1;
    const STOP: i32 = 2;

    match result {
        ERR_IO_PENDING => COUNT_PENDING,
        result if result < OK => STOP,
        _ => CONTINUE,
    }
}

#[repr(C)]
pub struct PreconnectRequestOutcome {
    log_result: i32,
    return_result: i32,
    barrier_fill_count: usize,
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_preconnect_request_finish(
    last_result: i32,
    num_sockets: usize,
    pending_count: usize,
) -> PreconnectRequestOutcome {
    let log_result = if last_result == ERR_IO_PENDING { OK } else { last_result };
    // The synchronous API reports success when no jobs remain pending.
    // Otherwise, fill the barrier entries that no pending job will report.
    let (return_result, barrier_fill_count) = if pending_count == 0 {
        (OK, 0)
    } else {
        (ERR_IO_PENDING, num_sockets.saturating_sub(pending_count))
    };
    PreconnectRequestOutcome { log_result, return_result, barrier_fill_count }
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_preconnect_result_combine(accumulated: i32, next: i32) -> i32 {
    // Preserve the greatest signed net error, including OK on mixed results.
    accumulated.max(next)
}

// Keep in sync with PreconnectCompletionAction in the C++ scheduling bridge.
mod preconnect_completion {
    pub const INVALID: i32 = -1;
    pub const CHECK_PROPAGATION_ENABLED: i32 = 0;
    pub const COMBINE_RESULTS: i32 = 1;
    pub const CHECK_ACTIVE_SOCKET: i32 = 2;
    pub const CHECK_IDLE_SOCKETS: i32 = 3;
    pub const INIT_HANDLE: i32 = 4;
    pub const SUCCEED: i32 = 5;
    pub const FAIL: i32 = 6;
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_preconnect_completion_step(action: i32, observed: i32) -> i32 {
    use preconnect_completion::*;

    match (action, observed) {
        (CHECK_PROPAGATION_ENABLED, 0) => SUCCEED,
        (CHECK_PROPAGATION_ENABLED, _) => COMBINE_RESULTS,
        (COMBINE_RESULTS, OK) => CHECK_ACTIVE_SOCKET,
        (INIT_HANDLE, OK) | (CHECK_ACTIVE_SOCKET, 0) | (CHECK_IDLE_SOCKETS, 0) => SUCCEED,
        // A pending replacement from Init is a failure for the preconnect.
        (COMBINE_RESULTS, _) | (INIT_HANDLE, _) => FAIL,
        (CHECK_ACTIVE_SOCKET, _) => CHECK_IDLE_SOCKETS,
        (CHECK_IDLE_SOCKETS, _) => INIT_HANDLE,
        _ => INVALID,
    }
}
