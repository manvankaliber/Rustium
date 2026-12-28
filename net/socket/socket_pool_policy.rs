// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// Resolve limits before allocating a pool. Only direct WebSockets use
// endpoint locking. Proxied WebSockets use the transport pool with its
// WebSocket-specific settings and the per-proxy group limit.
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PoolKind {
    Transport = 0,
    DirectWebSocket = 1,
    ProxiedWebSocket = 2,
}

#[repr(C)]
pub struct PoolPlan {
    pool_limit: usize,
    group_limit: usize,
    kind: PoolKind,
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_socket_pool_plan(
    direct: bool,
    websocket: bool,
    soft_cap: usize,
    proxy_cap: usize,
    group_limit: usize,
) -> PoolPlan {
    let kind = match (direct, websocket) {
        (_, false) => PoolKind::Transport,
        (true, true) => PoolKind::DirectWebSocket,
        (false, true) => PoolKind::ProxiedWebSocket,
    };
    if direct {
        PoolPlan { pool_limit: soft_cap, group_limit, kind }
    } else {
        PoolPlan { pool_limit: proxy_cap, group_limit: group_limit.min(proxy_cap), kind }
    }
}

// Keep these result types in sync with the private C++ transport pool bridge.
// No reference to a socket, group, or request survives a native operation.
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Admission {
    Connect = 0,
    WaitForGroup = 1,
    WaitForPool = 2,
    ReclaimIdle = 3,
    StillCapped = 4,
}

// A stalled group has already passed the per-group check. It can start work
// after at most one eviction; RequestSocketInternal rechecks admission itself.
#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_pool_pressure(capped: bool, idle: usize) -> Admission {
    if !capped {
        Admission::Connect
    } else if idle == 0 {
        Admission::WaitForPool
    } else {
        Admission::ReclaimIdle
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_admission(
    respect_limits: bool,
    group_has_slot: bool,
    capped: bool,
    idle: usize,
) -> Admission {
    if !respect_limits {
        Admission::Connect
    } else if !group_has_slot {
        Admission::WaitForGroup
    } else {
        rust_transport_pool_pressure(capped, idle)
    }
}

// A release may change the randomized cap. If all remaining idle sockets
// belong to the excluded group, a retry would make no progress. This path
// has historically returned the limit error without logging a new stall.
#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_after_reclaim(
    closed: bool,
    capped: bool,
    idle: usize,
) -> Admission {
    if !capped {
        Admission::Connect
    } else if closed && idle != 0 {
        Admission::ReclaimIdle
    } else {
        Admission::StillCapped
    }
}

#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CancelJob {
    Keep = 0,
    Remove = 1,
    RemoveAndWake = 2,
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_cancel_job(
    jobs: usize,
    waiting: usize,
    cancel_requested: bool,
    capped: bool,
) -> CancelJob {
    if jobs <= waiting {
        CancelJob::Keep
    } else if capped {
        CancelJob::RemoveAndWake
    } else if cancel_requested {
        CancelJob::Remove
    } else {
        CancelJob::Keep
    }
}

#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BoundCompletion {
    Deliver = 0,
    FailWithPendingError = 1,
    Requeue = 2,
}

// A flush takes precedence over a stale generation, even if the connect
// itself succeeded. Requeueing in that case would lose the pending error.
#[unsafe(no_mangle)]
pub extern "C" fn rust_transport_bound_completion(
    has_pending_error: bool,
    job_generation: i64,
    group_generation: i64,
) -> BoundCompletion {
    if has_pending_error {
        BoundCompletion::FailWithPendingError
    } else if job_generation != group_generation {
        BoundCompletion::Requeue
    } else {
        BoundCompletion::Deliver
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn only_direct_websockets_use_the_endpoint_lock_pool() {
        for (direct, websocket, expected) in [
            (true, false, PoolKind::Transport),
            (false, false, PoolKind::Transport),
            (true, true, PoolKind::DirectWebSocket),
            (false, true, PoolKind::ProxiedWebSocket),
        ] {
            let plan = rust_socket_pool_plan(direct, websocket, 256, 128, 255);
            assert_eq!(plan.kind, expected);
            assert_eq!(plan.pool_limit, if direct { 256 } else { 128 });
            assert_eq!(plan.group_limit, if direct { 255 } else { 128 });
        }
        let http = rust_socket_pool_plan(false, false, 256, 128, 6);
        assert_eq!(http.group_limit, 6);
    }

    #[test]
    fn direct_websockets_have_no_group_limit_or_idle_inventory() {
        for capped in [false, true] {
            assert_eq!(rust_transport_admission(false, true, capped, 0), Admission::Connect);
            assert_eq!(
                rust_transport_admission(true, true, capped, 0),
                if capped { Admission::WaitForPool } else { Admission::Connect }
            );
        }
    }

    #[test]
    fn group_limit_precedes_pool_pressure_unless_limits_are_disabled() {
        for capped in [false, true] {
            for idle in [0, 1, usize::MAX] {
                assert_eq!(
                    rust_transport_admission(true, false, capped, idle),
                    Admission::WaitForGroup
                );
                for slot in [false, true] {
                    assert_eq!(
                        rust_transport_admission(false, slot, capped, idle),
                        Admission::Connect
                    );
                }
            }
        }
        assert_eq!(rust_transport_admission(true, true, true, 0), Admission::WaitForPool);
        assert_eq!(rust_transport_admission(true, true, false, 0), Admission::Connect);
    }

    #[test]
    fn reclamation_stops_at_capacity_or_when_no_other_group_can_yield() {
        assert_eq!(rust_transport_admission(true, true, true, 3), Admission::ReclaimIdle);
        assert_eq!(rust_transport_after_reclaim(true, true, 2), Admission::ReclaimIdle);
        assert_eq!(rust_transport_after_reclaim(false, true, 2), Admission::StillCapped);
        assert_eq!(rust_transport_after_reclaim(true, true, 0), Admission::StillCapped);
        for idle in [0, 1] {
            assert_eq!(rust_transport_after_reclaim(true, false, idle), Admission::Connect);
        }
    }

    #[test]
    fn cancellation_preserves_jobs_needed_by_other_requests() {
        for cancel in [false, true] {
            for capped in [false, true] {
                for (jobs, requests) in [(0, 0), (1, 2), (2, 2), (usize::MAX, usize::MAX)] {
                    assert_eq!(
                        rust_transport_cancel_job(jobs, requests, cancel, capped),
                        CancelJob::Keep
                    );
                }
            }
            assert_eq!(rust_transport_cancel_job(2, 1, cancel, true), CancelJob::RemoveAndWake);
        }
        assert_eq!(rust_transport_cancel_job(1, 0, true, false), CancelJob::Remove);
        assert_eq!(rust_transport_cancel_job(1, 0, false, false), CancelJob::Keep);
    }

    #[test]
    fn flushed_request_is_never_requeued() {
        for generation in [42, 43] {
            assert_eq!(
                rust_transport_bound_completion(true, 42, generation),
                BoundCompletion::FailWithPendingError
            );
        }
        assert_eq!(rust_transport_bound_completion(false, 42, 43), BoundCompletion::Requeue);
        assert_eq!(rust_transport_bound_completion(false, 42, 42), BoundCompletion::Deliver);
    }
}
