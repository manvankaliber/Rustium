// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

#[cxx::bridge(namespace = "net::reporting_cache_impl")]
mod ffi {
    #[repr(u8)]
    enum ReportStatus {
        Queued = 0,
        Pending = 1,
        Doomed = 2,
        Success = 3,
    }

    enum ReportEvent {
        BeginDelivery,
        ClearPending,
        Remove,
    }

    struct ReportTransition {
        status: ReportStatus,
        notify: bool,
        erase: bool,
    }

    struct ReportEvictionCandidate {
        queued: i64,
        pending: bool,
    }

    struct DeliveryGroup {
        expires: i64,
        include_subdomains: bool,
    }

    struct ClientEvictionCandidate {
        last_used: i64,
        endpoint_count: usize,
    }

    struct ClientEviction {
        client: usize,
        count: usize,
    }

    struct GroupEvictionCandidate {
        expires: i64,
        last_used: i64,
        idle: i64,
        first_endpoint: usize,
        endpoint_count: usize,
    }

    struct EndpointEvictionCandidate {
        priority: i32,
        weight: i32,
    }

    struct EndpointEviction {
        group: usize,
        endpoint: usize,
    }

    struct ClientEvictionPlan {
        stale_groups: Vec<usize>,
        endpoints: Vec<EndpointEviction>,
    }

    struct GarbageReport {
        attempts: i32,
        age: i64,
        source: usize,
    }

    struct GarbagePlan {
        failed: Vec<usize>,
        expired: Vec<usize>,
        sources: Vec<usize>,
    }

    extern "Rust" {
        fn report_transition(
            status: ReportStatus,
            event: ReportEvent,
            delivery_success: bool,
        ) -> ReportTransition;
        fn select_report_to_evict(candidates: &[ReportEvictionCandidate]) -> usize;
        fn is_delivery_group_usable(expires: i64, now: i64) -> bool;
        fn select_subdomain_group(groups: &[DeliveryGroup], now: i64) -> usize;
        fn plan_global_eviction(
            clients: &[ClientEvictionCandidate],
            endpoint_count: usize,
            limit: usize,
        ) -> Vec<ClientEviction>;
        fn plan_client_eviction(
            groups: &[GroupEvictionCandidate],
            endpoints: &[EndpointEvictionCandidate],
            count: usize,
            now: i64,
            max_staleness: i64,
        ) -> ClientEvictionPlan;
        fn plan_garbage_collection(
            reports: &[GarbageReport],
            expired_source_count: usize,
            max_attempts: i32,
            max_age: i64,
        ) -> GarbagePlan;
    }
}

fn report_transition(
    status: ffi::ReportStatus,
    event: ffi::ReportEvent,
    delivery_success: bool,
) -> ffi::ReportTransition {
    use ffi::ReportEvent as Event;
    use ffi::ReportStatus as Status;

    let unchanged = (status, false, false);
    let (status, notify, erase) = match event {
        Event::BeginDelivery => match status {
            Status::Pending | Status::Doomed | Status::Success => unchanged,
            _ => (Status::Pending, true, false),
        },
        Event::ClearPending => match status {
            Status::Doomed | Status::Success => (status, false, true),
            _ => (Status::Queued, true, false),
        },
        Event::Remove => {
            let outcome = if delivery_success { Status::Success } else { Status::Doomed };
            match status {
                Status::Queued => (outcome, true, true),
                Status::Pending => (outcome, true, false),
                Status::Doomed if delivery_success => (Status::Success, true, false),
                _ => unchanged,
            }
        }
        _ => unreachable!("invalid report event"),
    };
    ffi::ReportTransition { status, notify, erase }
}

fn select_report_to_evict(candidates: &[ffi::ReportEvictionCandidate]) -> usize {
    candidates
        .iter()
        .enumerate()
        .filter(|(_, report)| !report.pending)
        .min_by_key(|(index, report)| (report.queued, *index))
        .map_or(candidates.len(), |(index, _)| index)
}

fn is_delivery_group_usable(expires: i64, now: i64) -> bool {
    expires > now
}

fn select_subdomain_group(groups: &[ffi::DeliveryGroup], now: i64) -> usize {
    groups
        .iter()
        .position(|group| group.include_subdomains && is_delivery_group_usable(group.expires, now))
        .unwrap_or(groups.len())
}

fn plan_global_eviction(
    clients: &[ffi::ClientEvictionCandidate],
    endpoint_count: usize,
    limit: usize,
) -> Vec<ffi::ClientEviction> {
    let mut excess = endpoint_count.saturating_sub(limit);
    let order: Vec<_> = clients
        .iter()
        .enumerate()
        .map(|(index, client)| Reverse((client.last_used, index)))
        .collect();
    let mut order = BinaryHeap::from(order);

    let mut plan = Vec::new();
    while excess != 0 {
        let Some(Reverse((_, client))) = order.pop() else {
            break;
        };
        // Every step except a possible final partial eviction removes the
        // whole client. A final step may overshoot by deleting stale groups.
        let count = excess.min(clients[client].endpoint_count);
        plan.push(ffi::ClientEviction { client, count });
        excess -= count;
    }
    plan
}

fn plan_client_eviction(
    groups: &[ffi::GroupEvictionCandidate],
    endpoints: &[ffi::EndpointEvictionCandidate],
    count: usize,
    now: i64,
    max_staleness: i64,
) -> ffi::ClientEvictionPlan {
    let mut plan = ffi::ClientEvictionPlan { stale_groups: Vec::new(), endpoints: Vec::new() };
    let mut remaining = count;
    let mut active_groups = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        if group.expires < now || group.idle > max_staleness {
            plan.stale_groups.push(index);
            remaining = remaining.saturating_sub(group.endpoint_count);
        } else {
            // Older groups rank first, with more endpoints breaking ties.
            // The input index preserves native group order for equal ranks.
            active_groups.push((Reverse(group.last_used), group.endpoint_count, Reverse(index)));
        }
    }
    if remaining == 0 {
        return plan;
    }

    let mut active_groups = BinaryHeap::from(active_groups);
    let mut endpoint_orders = vec![None; groups.len()];
    for _ in 0..remaining {
        let (last_used, count, Reverse(group)) =
            active_groups.pop().expect("client has too few endpoints");
        let order = endpoint_orders[group].get_or_insert_with(|| {
            let candidate = &groups[group];
            let first = candidate.first_endpoint;
            let mut order: Vec<_> = (first..first + candidate.endpoint_count).collect();
            // Popping the last entry selects the highest numerical priority,
            // then lowest weight, then the earliest input endpoint.
            order.sort_unstable_by_key(|&index| {
                let endpoint = &endpoints[index];
                (endpoint.priority, Reverse(endpoint.weight), Reverse(index))
            });
            order
        });
        let endpoint = order.pop().expect("endpoint group is empty");
        plan.endpoints.push(ffi::EndpointEviction { group, endpoint });
        if count > 1 {
            active_groups.push((last_used, count - 1, Reverse(group)));
        }
    }
    plan
}

fn plan_garbage_collection(
    reports: &[ffi::GarbageReport],
    expired_source_count: usize,
    max_attempts: i32,
    max_age: i64,
) -> ffi::GarbagePlan {
    // Source slots follow the native token order. A report without a matching
    // expired source carries the slot just beyond the end.
    let mut retained_sources = vec![false; expired_source_count];
    let mut failed = Vec::new();
    let mut expired = Vec::new();
    for (index, report) in reports.iter().enumerate() {
        if report.attempts >= max_attempts {
            failed.push(index);
        } else if report.age >= max_age {
            expired.push(index);
        } else if let Some(retained) = retained_sources.get_mut(report.source) {
            *retained = true;
        }
    }

    let sources = retained_sources
        .into_iter()
        .enumerate()
        .filter_map(|(source, retained)| (!retained).then_some(source))
        .collect();
    ffi::GarbagePlan { failed, expired, sources }
}
