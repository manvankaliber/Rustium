// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Scheduling and socket lifecycle policy for the HTTP stream pool.
//!
//! Chromium owns the sockets, groups, and tasks. Each decision is applied before
//! the next observation so closing a socket can update the pool's capacity and
//! processing a request can change the set of stalled groups.

#[cxx::bridge(namespace = "net::stream_pool")]
mod ffi {
    enum PendingAction {
        Dispatch,
        ReclaimIdle,
        Stop,
    }

    struct StalledPriority {
        has_priority: bool,
        priority: i32,
    }

    enum SocketObservation {
        ConnectedIdle,
        Connected,
        Disconnected,
    }

    #[repr(u8)]
    enum SocketStatus {
        Usable = 0,
        IdleTimeLimitExpired = 1,
        UnexpectedData = 2,
        RemoteClosed = 3,
        ReturnedClosed = 4,
        OutdatedGeneration = 5,
        ExceededLimits = 6,
    }

    enum IdleScanMode {
        Reuse,
        Prune,
        ForceClose,
    }

    enum IdleAction {
        Keep,
        Select,
        Close,
    }

    extern "Rust" {
        fn allocation_below_hard_limit(
            active: usize,
            soft_limit: usize,
            extra_capacity: usize,
            limit_ignoring_requests: usize,
        ) -> bool;
        fn pool_limit_reached(
            active: usize,
            soft_limit: usize,
            extra_capacity: usize,
            capped: bool,
        ) -> bool;
        fn group_limit_reached(active: usize, limit: usize) -> bool;
        fn pending_action(
            active: usize,
            soft_limit: usize,
            extra_capacity: usize,
            capped: bool,
            idle_count: usize,
        ) -> PendingAction;
        fn consider_stalled_priority(state: &mut StalledPriority, priority: i32) -> bool;
        fn idle_time_limit_expired(
            was_used: bool,
            age_us: i64,
            used_timeout_us: i64,
            unused_timeout_us: i64,
        ) -> bool;
        fn idle_socket_status(observation: SocketObservation, require_idle: bool) -> SocketStatus;
        fn returned_socket_status(
            observation: SocketObservation,
            generation: i64,
            current_generation: i64,
        ) -> SocketStatus;
        fn returned_socket_at_capacity(at_limit: bool) -> SocketStatus;
        fn idle_scan_action(
            mode: IdleScanMode,
            usable: bool,
            used: bool,
            has_selection: bool,
        ) -> IdleAction;
        fn can_complete_group(
            active: usize,
            has_manager: bool,
            has_alt_svc_manager: bool,
            shutting_down_count: usize,
        ) -> bool;
    }
}

use ffi::{
    IdleAction, IdleScanMode, PendingAction, SocketObservation, SocketStatus, StalledPriority,
};

fn hard_limit_reached(active: usize, soft_limit: usize, extra_capacity: usize) -> bool {
    active >= soft_limit.wrapping_add(extra_capacity)
}

fn allocation_below_hard_limit(
    active: usize,
    soft_limit: usize,
    extra_capacity: usize,
    limit_ignoring_requests: usize,
) -> bool {
    limit_ignoring_requests != 0 || !hard_limit_reached(active, soft_limit, extra_capacity)
}

fn pool_limit_reached(
    active: usize,
    soft_limit: usize,
    extra_capacity: usize,
    capped: bool,
) -> bool {
    hard_limit_reached(active, soft_limit, extra_capacity) || (capped && active >= soft_limit)
}

fn group_limit_reached(active: usize, limit: usize) -> bool {
    active >= limit
}

fn pending_action(
    active: usize,
    soft_limit: usize,
    extra_capacity: usize,
    capped: bool,
    idle_count: usize,
) -> PendingAction {
    if !pool_limit_reached(active, soft_limit, extra_capacity, capped) {
        PendingAction::Dispatch
    } else if idle_count != 0 {
        PendingAction::ReclaimIdle
    } else {
        PendingAction::Stop
    }
}

fn consider_stalled_priority(state: &mut StalledPriority, priority: i32) -> bool {
    // When priorities tie, retain the first group in native map order.
    if state.has_priority && priority <= state.priority {
        return false;
    }
    state.has_priority = true;
    state.priority = priority;
    true
}

fn idle_time_limit_expired(
    was_used: bool,
    age_us: i64,
    used_timeout_us: i64,
    unused_timeout_us: i64,
) -> bool {
    age_us >= if was_used { used_timeout_us } else { unused_timeout_us }
}

fn idle_socket_status(observation: SocketObservation, require_idle: bool) -> SocketStatus {
    match observation {
        SocketObservation::ConnectedIdle => SocketStatus::Usable,
        SocketObservation::Connected if !require_idle => SocketStatus::Usable,
        SocketObservation::Connected => SocketStatus::UnexpectedData,
        SocketObservation::Disconnected => SocketStatus::RemoteClosed,
        _ => unreachable!("invalid socket observation"),
    }
}

fn returned_socket_status(
    observation: SocketObservation,
    generation: i64,
    current_generation: i64,
) -> SocketStatus {
    match observation {
        SocketObservation::Disconnected => SocketStatus::ReturnedClosed,
        SocketObservation::Connected => SocketStatus::UnexpectedData,
        SocketObservation::ConnectedIdle if generation != current_generation => {
            SocketStatus::OutdatedGeneration
        }
        SocketObservation::ConnectedIdle => SocketStatus::Usable,
        _ => unreachable!("invalid socket observation"),
    }
}

fn returned_socket_at_capacity(at_limit: bool) -> SocketStatus {
    if at_limit {
        SocketStatus::ExceededLimits
    } else {
        SocketStatus::Usable
    }
}

fn idle_scan_action(
    mode: IdleScanMode,
    usable: bool,
    used: bool,
    has_selection: bool,
) -> IdleAction {
    if mode == IdleScanMode::ForceClose || !usable {
        IdleAction::Close
    } else if mode == IdleScanMode::Reuse && (used || !has_selection) {
        // The latest usable used socket wins. If none were used, retain the
        // first usable socket in the list.
        IdleAction::Select
    } else {
        IdleAction::Keep
    }
}

fn can_complete_group(
    active: usize,
    has_manager: bool,
    has_alt_svc_manager: bool,
    shutting_down_count: usize,
) -> bool {
    active == 0 && !has_manager && !has_alt_svc_manager && shutting_down_count == 0
}
