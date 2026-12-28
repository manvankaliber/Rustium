// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Memory-cache LRU, including sparse children, and the shared byte budget.

use std::collections::{BTreeSet, HashMap};

#[cxx::bridge(namespace = "disk_cache::memory_budget")]
mod ffi {
    extern "Rust" {
        type Budget;
        fn new_budget() -> Box<Budget>;
        fn insert(self: &mut Budget, parent: usize) -> usize;
        fn touch(self: &mut Budget, id: usize);
        fn remove(self: &mut Budget, id: usize);
        fn traversal(self: &Budget, skip_children: bool) -> Vec<usize>;
        fn size(self: &Budget) -> i64;
        fn baseline(self: &Budget) -> i32;
        fn set_baseline(self: &mut Budget, value: i32);
        fn set_current_limit(self: &mut Budget, value: i32, defer_eviction: bool);
        fn modify(self: &mut Budget, delta: i32);
        fn over_limit(self: &Budget) -> bool;
        fn eviction_target(self: &Budget) -> i32;
    }
}

pub struct Budget {
    next_id: usize,
    clock: u64,
    order: BTreeSet<(u64, usize)>,
    entries: HashMap<usize, (u64, usize)>,
    size: i64,
    baseline: i32,
    limit: i32,
}

fn new_budget() -> Box<Budget> {
    Box::new(Budget {
        next_id: 0,
        clock: 0,
        order: BTreeSet::new(),
        entries: HashMap::new(),
        size: 0,
        baseline: 0,
        limit: 0,
    })
}

impl Budget {
    fn next_stamp(&mut self) -> u64 {
        self.clock = self.clock.checked_add(1).expect("memory cache recency exhausted");
        self.clock
    }

    fn insert(&mut self, parent: usize) -> usize {
        self.next_id = self.next_id.checked_add(1).expect("memory cache IDs exhausted");
        let stamp = self.next_stamp();
        self.entries.insert(self.next_id, (stamp, parent));
        self.order.insert((stamp, self.next_id));
        self.next_id
    }

    fn touch(&mut self, id: usize) {
        let stamp = self.next_stamp();
        let entry = self.entries.get_mut(&id).expect("unknown memory cache entry");
        self.order.remove(&(entry.0, id));
        entry.0 = stamp;
        self.order.insert((stamp, id));
    }

    fn remove(&mut self, id: usize) {
        let (stamp, _) = self.entries.remove(&id).expect("unknown memory cache entry");
        self.order.remove(&(stamp, id));
    }

    fn traversal(&self, skip_children: bool) -> Vec<usize> {
        let mut result = Vec::with_capacity(self.order.len());
        let mut previous = 0;
        for &(_, id) in &self.order {
            if skip_children && previous != 0 && self.entries[&id].1 == previous {
                continue;
            }
            result.push(id);
            previous = id;
        }
        result
    }

    fn size(&self) -> i64 {
        self.size
    }
    fn baseline(&self) -> i32 {
        self.baseline
    }
    #[cfg(test)]
    fn current_limit(&self) -> i32 {
        self.limit
    }
    fn set_baseline(&mut self, value: i32) {
        self.baseline = value;
    }

    fn set_current_limit(&mut self, value: i32, defer_eviction: bool) {
        self.limit = if defer_eviction {
            value.max(i32::try_from(self.size).unwrap_or(i32::MAX))
        } else {
            value
        };
    }

    fn modify(&mut self, delta: i32) {
        self.size += i64::from(delta);
    }
    fn over_limit(&self) -> bool {
        self.size > i64::from(self.limit)
    }
    fn eviction_target(&self) -> i32 {
        self.limit - self.limit / 10
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traverses_lru_and_skips_only_adjacent_children_of_each_candidate() {
        let mut budget = new_budget();
        let parent = budget.insert(0);
        let child = budget.insert(parent);
        let other = budget.insert(0);
        let later_child = budget.insert(parent);
        assert_eq!(budget.traversal(false), [parent, child, other, later_child]);
        assert_eq!(budget.traversal(true), [parent, other, later_child]);
        budget.touch(parent);
        assert_eq!(budget.traversal(true), [child, other, later_child, parent]);
        budget.remove(child);
        assert_eq!(budget.traversal(true), [other, later_child, parent]);
    }

    #[test]
    fn updating_limits_defers_eviction_and_growth_uses_hysteresis() {
        let mut budget = new_budget();
        budget.set_baseline(100);
        budget.set_current_limit(100, false);
        budget.modify(90);
        budget.set_current_limit(50, true);
        assert_eq!(budget.current_limit(), 90);
        assert!(!budget.over_limit());
        budget.modify(1);
        assert!(budget.over_limit());
        assert_eq!(budget.eviction_target(), 81);
        budget.modify(-1);
        assert!(!budget.over_limit());
    }
}
