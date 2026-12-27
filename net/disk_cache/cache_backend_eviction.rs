// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Blockfile eviction timing and ranking policy. Native code owns mapped
//! ranking blocks and performs the selected reads, updates and task posts.

#[cxx::bridge(namespace = "disk_cache::eviction_policy")]
mod ffi {
    struct ReuseUpdate {
        count: i32,
        modified: bool,
        old_list: i32,
        new_list: i32,
    }
    struct RefetchUpdate {
        reuse: i32,
        refetch: i32,
    }

    extern "Rust" {
        type TrimState;
        fn new_trim_state() -> Box<TrimState>;
        fn reset(self: &mut TrimState, high_water: i32, index_size: i32);
        fn trimming(self: &TrimState) -> bool;
        fn set_trimming(self: &mut TrimState, active: bool);
        fn set_test_mode(self: &mut TrimState);
        fn test_mode(self: &TrimState) -> bool;
        fn defer_possible(self: &TrimState, bytes: i64) -> bool;
        fn should_trim(self: &mut TrimState, loaded: bool) -> bool;
        fn start_delay(self: &mut TrimState) -> bool;
        fn finish_delay(self: &mut TrimState) -> bool;
        fn wants_more(self: &TrimState, empty: bool, bytes: i64) -> bool;
        fn should_trim_deleted(self: &TrimState, entries: i32, deleted: i32) -> bool;
        fn first_eviction(self: &mut TrimState) -> bool;
        fn over_work_budget(empty: bool, deleted: i32, elapsed_ms: i64) -> bool;
        fn wants_deleted_node(empty: bool, deleted: i32, elapsed_ms: i64) -> bool;
        fn rank(reuse: i32) -> i32;
        fn opened(reuse: i32) -> ReuseUpdate;
        fn refetched(reuse: i32, refetch: i32) -> RefetchUpdate;
        fn old_enough(age_hours: i64, list: i32) -> bool;
        fn select_by_length(
            entries: i32,
            deleted: i32,
            no_use: i32,
            low_use: i32,
            old_low: bool,
            old_high: bool,
        ) -> i32;
    }
}

const MARGIN: i32 = 1024 * 1024;
const MAX_DELAYS: i32 = 60;
const HIGH_USE: i32 = 10;
const TARGET_HOURS: i64 = 24 * 7;

pub struct TrimState {
    target: i32,
    index_size: i32,
    delays: i32,
    delay_posted: bool,
    trimming: bool,
    test_mode: bool,
    first: bool,
}

fn new_trim_state() -> Box<TrimState> {
    Box::new(TrimState {
        target: 0,
        index_size: 0,
        delays: 0,
        delay_posted: false,
        trimming: false,
        test_mode: false,
        first: true,
    })
}

impl TrimState {
    fn reset(&mut self, high_water: i32, index_size: i32) {
        self.target = high_water.saturating_sub(MARGIN).max(0);
        self.index_size = index_size;
        self.delays = 0;
        self.delay_posted = false;
        self.trimming = false;
        self.test_mode = false;
        self.first = true;
    }

    fn trimming(&self) -> bool {
        self.trimming
    }
    fn set_trimming(&mut self, active: bool) {
        self.trimming = active;
    }
    fn set_test_mode(&mut self) {
        self.test_mode = true;
    }
    fn test_mode(&self) -> bool {
        self.test_mode
    }

    fn defer_possible(&self, bytes: i64) -> bool {
        // The native FallingBehind helper historically used an int.
        bytes as i32 <= self.target - MARGIN * 20 && self.delays < MAX_DELAYS
    }

    fn should_trim(&mut self, loaded: bool) -> bool {
        if loaded {
            return false;
        }
        self.delays = 0;
        true
    }

    fn start_delay(&mut self) -> bool {
        if self.delay_posted {
            return false;
        }
        self.delay_posted = true;
        self.delays += 1;
        true
    }

    fn finish_delay(&mut self) -> bool {
        self.delay_posted = false;
        self.delays < MAX_DELAYS
    }

    fn wants_more(&self, empty: bool, bytes: i64) -> bool {
        let target = if empty { 0 } else { i64::from(self.target) };
        bytes > target || self.test_mode
    }

    fn should_trim_deleted(&self, entries: i32, deleted: i32) -> bool {
        let load = entries.wrapping_mul(100) / self.index_size;
        let max_length = if load < 25 { entries.wrapping_mul(2) / 5 } else { entries / 4 };
        !self.test_mode && deleted > max_length
    }

    fn first_eviction(&mut self) -> bool {
        std::mem::take(&mut self.first)
    }
}

fn over_work_budget(empty: bool, deleted: i32, elapsed_ms: i64) -> bool {
    !empty && (deleted > 20 || elapsed_ms > 20)
}

fn wants_deleted_node(empty: bool, deleted: i32, elapsed_ms: i64) -> bool {
    empty || (deleted < 20 && elapsed_ms < 20)
}

fn rank(reuse: i32) -> i32 {
    if reuse == 0 {
        0
    } else if reuse < HIGH_USE {
        1
    } else {
        2
    }
}

fn opened(reuse: i32) -> ffi::ReuseUpdate {
    let count = reuse.saturating_add(1);
    // Promotion occurs only when crossing one of the persisted thresholds.
    let old_list = if count == 1 {
        0
    } else if count == HIGH_USE {
        1
    } else {
        -1
    };
    ffi::ReuseUpdate { count, modified: count != reuse, old_list, new_list: old_list + 1 }
}

fn refetched(reuse: i32, refetch: i32) -> ffi::RefetchUpdate {
    let refetch = refetch.saturating_add(1);
    let reuse =
        if refetch > HIGH_USE && reuse < HIGH_USE { HIGH_USE } else { reuse.wrapping_add(1) };
    ffi::RefetchUpdate { reuse, refetch }
}

fn old_enough(age_hours: i64, list: i32) -> bool {
    age_hours > TARGET_HOURS * (1_i64 << list)
}

fn select_by_length(
    entries: i32,
    deleted: i32,
    no_use: i32,
    low_use: i32,
    old_low: bool,
    old_high: bool,
) -> i32 {
    let live = entries - deleted;
    if no_use > live / 3 {
        return 0;
    }
    let (list, old_enough) = if low_use > live / 3 { (1, old_low) } else { (2, old_high) };
    if !old_enough && no_use > live / 10 {
        0
    } else {
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_is_coalesced_bounded_and_reset_when_trim_starts() {
        let mut trim = new_trim_state();
        trim.reset(100 * MARGIN, 100);
        for n in 1..=MAX_DELAYS {
            assert!(trim.start_delay());
            assert!(!trim.start_delay());
            assert_eq!(trim.finish_delay(), n < MAX_DELAYS);
        }
        assert!(!trim.defer_possible(0));
        assert!(trim.should_trim(false));
        assert!(trim.defer_possible(0));
        assert!(!trim.should_trim(true));
        assert!(trim.first_eviction());
        assert!(!trim.first_eviction());
    }

    #[test]
    fn rank_promotes_on_reuse_and_prefers_old_enough_tails() {
        let reuse = opened(9);
        assert!(reuse.modified);
        assert_eq!((reuse.count, reuse.old_list, reuse.new_list), (10, 1, 2));
        assert!(!opened(i32::MAX).modified);
        assert_eq!(refetched(3, 10).reuse, 10);
        assert!(!old_enough(168, 0));
        assert_eq!(select_by_length(100, 0, 20, 10, true, false), 0);
        assert_eq!(select_by_length(100, 0, 20, 10, false, true), 2);
    }
}
