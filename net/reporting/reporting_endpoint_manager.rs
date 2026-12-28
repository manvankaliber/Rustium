// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::reporting_endpoint_manager")]
mod ffi {
    extern "Rust" {
        type EndpointSelection;

        fn new_selection() -> Box<EndpointSelection>;
        fn check_backoff(self: &EndpointSelection, priority: i32) -> bool;
        fn add_candidate(self: &mut EndpointSelection, index: usize, priority: i32, weight: i32);
        fn prepare_draw(self: &mut EndpointSelection) -> bool;
        fn draw_upper(self: &EndpointSelection) -> i32;
        fn accept_draw(self: &mut EndpointSelection, value: i32) -> bool;
        fn selected_index(self: &EndpointSelection) -> usize;
    }
}

#[derive(Default)]
struct EndpointSelection {
    best_priority: Option<i32>,
    // Native index and cumulative weight, in traversal order.
    candidates: Vec<(usize, u64)>,
    total_weight: u64,
    draw_limit: u64,
    first_shift: u32,
    shift: u32,
    partial_draw: u64,
    selected: usize,
}

fn new_selection() -> Box<EndpointSelection> {
    Box::new(EndpointSelection::default())
}

impl EndpointSelection {
    fn check_backoff(&self, priority: i32) -> bool {
        self.best_priority.map_or(true, |best| priority <= best)
    }

    fn add_candidate(&mut self, index: usize, priority: i32, weight: i32) {
        // A corrupt persisted endpoint must not displace valid candidates.
        let Ok(weight) = u64::try_from(weight) else { return };
        if self.best_priority != Some(priority) {
            self.best_priority = Some(priority);
            self.candidates.clear();
            self.total_weight = 0;
        }
        self.total_weight += weight;
        self.candidates.push((index, self.total_weight));
    }

    fn prepare_draw(&mut self) -> bool {
        if self.candidates.is_empty() {
            return false;
        }
        self.draw_limit = if self.total_weight == 0 {
            self.candidates.len() as u64 - 1
        } else {
            self.total_weight - 1
        };
        // Use the ordinary single inclusive int draw when the limit fits.
        // For larger sums, concatenate 31-bit draws and reject out-of-range
        // samples. Each accepted position then has the same probability.
        let highest_bit = 63_u32.saturating_sub(self.draw_limit.leading_zeros());
        self.first_shift = highest_bit / 31 * 31;
        self.shift = self.first_shift;
        self.partial_draw = 0;
        true
    }

    fn draw_upper(&self) -> i32 {
        if self.shift == self.first_shift {
            (self.draw_limit >> self.shift) as i32
        } else {
            i32::MAX
        }
    }

    fn accept_draw(&mut self, value: i32) -> bool {
        assert!((0..=self.draw_upper()).contains(&value));
        self.partial_draw |= (value as u64) << self.shift;
        if self.shift != 0 {
            self.shift -= 31;
            return false;
        }
        if self.partial_draw > self.draw_limit {
            self.partial_draw = 0;
            self.shift = self.first_shift;
            return false;
        }
        let position = if self.total_weight == 0 {
            self.partial_draw as usize
        } else {
            self.candidates.partition_point(|&(_, weight)| weight <= self.partial_draw)
        };
        self.selected = self.candidates[position].0;
        true
    }

    fn selected_index(&self) -> usize {
        self.selected
    }
}
