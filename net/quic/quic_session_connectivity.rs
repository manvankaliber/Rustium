// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::{HashMap, HashSet};

#[cxx::bridge(namespace = "net::quic_session_connectivity")]
mod ffi {
    struct MonitorStats {
        collect: bool,
        active: usize,
        degrading: usize,
        all_degraded: i32,
        has_speculative_count: bool,
        speculative_count: usize,
        all_percentage: i32,
        active_percentage: i32,
    }
    struct Event {
        tracked: bool,
        sample: usize,
        record: bool,
    }

    extern "Rust" {
        type Monitor;
        fn new_monitor(default_network: i64) -> Box<Monitor>;
        fn stats(self: &Monitor, disconnect_notification: bool, affected: i64) -> MonitorStats;
        fn degrading_count(self: &Monitor) -> usize;
        fn write_error_count(self: &Monitor, error: i32) -> usize;
        fn set_initial(self: &mut Monitor, network: i64);
        fn degrade(self: &mut Monitor, session: usize, network: i64) -> Event;
        fn resume(self: &mut Monitor, session: usize, network: i64);
        fn write_error(self: &mut Monitor, session: usize, network: i64, error: i32) -> Event;
        fn handshake_closed(
            self: &mut Monitor,
            network: i64,
            record: bool,
            packet_write_error: bool,
        );
        fn register_session(self: &mut Monitor, session: usize, network: i64);
        fn remove(self: &mut Monitor, session: usize);
        fn default_changed(self: &mut Monitor, network: i64);
        fn ip_changed(self: &mut Monitor, invalid_network: i64);

        type NetworkHistory;
        fn new_network_history() -> Box<NetworkHistory>;
        fn mark_working(self: &mut NetworkHistory);
        fn clear(self: &mut NetworkHistory);
        fn has_worked(self: &NetworkHistory) -> bool;

        // Chromium retains the observer registration. The cache keeps a stable
        // owned C string, replaced only on an incoming connection-type change.
        type NetworkDescription;
        fn new_network_description() -> Box<NetworkDescription>;
        fn update(self: &mut NetworkDescription, ty: i32);
        fn connection_type(self: &NetworkDescription) -> i32;

        type ClockSkew;
        fn new_clock_skew(ticks: i64, wall: i64) -> Box<ClockSkew>;
        fn clone_clock(self: &ClockSkew) -> Box<ClockSkew>;
        fn observe(self: &mut ClockSkew, ticks: i64, wall: i64) -> bool;
    }
}

pub struct Monitor {
    network: i64,
    active: HashSet<usize>,
    degrading: HashSet<usize>,
    all_degraded: i32,
    speculative: Option<usize>,
    write_errors: HashMap<i32, usize>,
    packet_write_errors: usize,
}

fn new_monitor(network: i64) -> Box<Monitor> {
    Box::new(Monitor {
        network,
        active: HashSet::new(),
        degrading: HashSet::new(),
        all_degraded: 0,
        speculative: None,
        write_errors: HashMap::new(),
        packet_write_errors: 0,
    })
}

impl Monitor {
    fn stats(&self, disconnect_notification: bool, affected: i64) -> ffi::MonitorStats {
        let active = self.active.len();
        let degrading = self.degrading.len();
        let speculative_count = self.speculative.unwrap_or(0);
        ffi::MonitorStats {
            collect: !disconnect_notification || affected == self.network,
            active,
            degrading,
            all_degraded: self.all_degraded,
            has_speculative_count: self.speculative.is_some(),
            speculative_count,
            all_percentage: if speculative_count == 0 {
                0
            } else {
                (f64::from(self.all_degraded) * 100.0 / speculative_count as f64) as i32
            },
            active_percentage: if active == 0 {
                0
            } else {
                (degrading.min(i32::MAX as usize) as f64 * 100.0 / active as f64) as i32
            },
        }
    }

    fn degrading_count(&self) -> usize {
        self.degrading.len()
    }
    fn write_error_count(&self, error: i32) -> usize {
        self.write_errors.get(&error).copied().unwrap_or(0)
    }
    fn set_initial(&mut self, network: i64) {
        self.network = network;
    }

    fn degrade(&mut self, session: usize, network: i64) -> ffi::Event {
        let mut result = ffi::Event { tracked: network == self.network, record: false, sample: 0 };
        if !result.tracked {
            return result;
        }
        self.degrading.insert(session);
        self.active.insert(session);
        self.all_degraded = self.all_degraded.saturating_add(1);
        result.record = self.speculative.is_some();
        if result.record {
            result.sample = self.packet_write_errors;
        } else {
            self.speculative = Some(self.active.len().min(i32::MAX as usize));
        }
        result
    }

    fn resume(&mut self, session: usize, network: i64) {
        if network == self.network {
            self.degrading.remove(&session);
            self.active.insert(session);
            self.all_degraded = 0;
            self.speculative = None;
        }
    }

    fn write_error(&mut self, session: usize, network: i64, error: i32) -> ffi::Event {
        use crate::errors::{ERR_ACCESS_DENIED, ERR_ADDRESS_UNREACHABLE, ERR_INTERNET_DISCONNECTED};
        let tracked = network == self.network;
        let mut result = ffi::Event { tracked, record: false, sample: 0 };
        if tracked {
            self.active.insert(session);
            let count = self.write_errors.entry(error).or_default();
            *count = count.wrapping_add(1);
            result.record = self.degrading.contains(&session);
            if self.speculative.is_none() &&
                matches!(error, ERR_ACCESS_DENIED | ERR_ADDRESS_UNREACHABLE | ERR_INTERNET_DISCONNECTED) {
                self.speculative = Some(self.active.len().min(i32::MAX as usize));
            }
        }
        result
    }

    fn handshake_closed(&mut self, network: i64, record: bool, packet_write_error: bool) {
        if network == self.network && record && packet_write_error {
            self.packet_write_errors = self.packet_write_errors.wrapping_add(1);
        }
    }
    fn register_session(&mut self, session: usize, network: i64) {
        if network == self.network {
            self.active.insert(session);
            if let Some(count) = &mut self.speculative {
                *count = count.saturating_add(1).min(i32::MAX as usize);
            }
        }
    }
    fn remove(&mut self, session: usize) {
        self.degrading.remove(&session);
        self.active.remove(&session);
    }
    fn default_changed(&mut self, network: i64) {
        self.network = network;
        self.active.clear();
        self.degrading.clear();
        self.speculative = None;
        self.write_errors.clear();
        self.packet_write_errors = 0;
    }
    fn ip_changed(&mut self, invalid_network: i64) {
        debug_assert_eq!(self.network, invalid_network);
        self.degrading.clear();
        self.write_errors.clear();
    }
}

pub struct NetworkHistory(bool);
fn new_network_history() -> Box<NetworkHistory> {
    Box::new(NetworkHistory(false))
}
impl NetworkHistory {
    fn mark_working(&mut self) {
        self.0 = true;
    }
    fn clear(&mut self) {
        self.0 = false;
    }
    fn has_worked(&self) -> bool {
        self.0
    }
}

pub struct NetworkDescription(i32);
fn new_network_description() -> Box<NetworkDescription> {
    Box::new(NetworkDescription(0))
}
impl NetworkDescription {
    fn update(&mut self, ty: i32) {
        self.0 = ty;
    }
    fn connection_type(&self) -> i32 {
        self.0
    }
}

#[derive(Clone)]
pub struct ClockSkew {
    ticks: i64,
    wall: i64,
}
fn new_clock_skew(ticks: i64, wall: i64) -> Box<ClockSkew> {
    Box::new(ClockSkew { ticks, wall })
}
impl ClockSkew {
    fn clone_clock(&self) -> Box<Self> {
        Box::new(self.clone())
    }
    fn observe(&mut self, ticks: i64, wall: i64) -> bool {
        let tick_delta = ticks.saturating_sub(self.ticks);
        let wall_delta = wall.saturating_sub(self.wall);
        self.ticks = ticks;
        self.wall = wall;
        // A saturated right operand is an infinite TimeDelta. Chromium gives
        // its sign precedence when subtracting it from a finite delta.
        let offset = if tick_delta == i64::MAX || tick_delta == i64::MIN {
            assert_ne!(wall_delta, tick_delta);
            !tick_delta
        } else {
            wall_delta.saturating_sub(tick_delta)
        };
        offset >= 1_000_000
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn degradation_and_registration_preserve_speculative_counters() {
        let mut monitor = new_monitor(1);
        monitor.register_session(1, 1);
        assert!(!monitor.degrade(1, 1).record);
        assert!(monitor.degrade(1, 1).record);
        monitor.register_session(2, 1);
        monitor.remove(1);
        let stats = monitor.stats(false, 0);
        assert_eq!((stats.active, stats.degrading, stats.all_degraded), (1, 0, 2));
        assert_eq!(stats.speculative_count, 2);
        monitor.default_changed(2);
        assert!(!monitor.stats(true, 1).collect);
        assert!(!monitor.stats(true, 2).has_speculative_count);
        assert_eq!(monitor.stats(true, 2).all_degraded, 2);
    }

    #[test]
    fn clock_skew_adopts_each_observation_even_without_skew() {
        let mut clock = new_clock_skew(0, 0);
        assert!(!clock.observe(1, 1_000_000));
        assert!(clock.observe(2, 2_000_001));
        assert!(!clock.observe(3, 2_000_000));
    }
}
