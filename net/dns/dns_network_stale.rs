// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use crate::errors::{ERR_DNS_CACHE_MISS, ERR_IO_PENDING, ERR_NAME_NOT_RESOLVED};

#[cxx::bridge(namespace = "net::dns_stale_lookup")]
mod ffi {
    #[derive(Debug, PartialEq, Eq)]
    enum Winner {
        Cache,
        Network,
        Cancelled,
    }

    struct Completion {
        winner: Winner,
        result: i32,
    }

    extern "Rust" {
        type Race;
        fn new_race() -> Box<Race>;
        fn cache_result(self: &mut Race, error: i32, stale: bool, stale_allowed: bool) -> bool;
        fn allow_stale(
            self: &Race,
            expired: i64,
            max_expired: i64,
            hits: i32,
            max_hits: i32,
            changes: i32,
            allow_other_network: bool,
        ) -> bool;
        fn has_cache(self: &Race) -> bool;
        fn discard_cache(self: &mut Race);
        fn network_returned(self: &mut Race, result: i32) -> bool;
        fn network_finished(
            self: &mut Race,
            result: i32,
            use_stale_on_nxdomain: bool,
        ) -> Completion;
        fn timer_fired(self: &mut Race, resolver_alive: bool) -> Completion;
    }
}

use ffi::{Completion, Winner};

struct Race {
    cache: i32,
    finished: bool,
}

fn new_race() -> Box<Race> {
    Box::new(Race { cache: ERR_DNS_CACHE_MISS, finished: false })
}

impl Race {
    fn has_cache(&self) -> bool {
        self.cache != ERR_DNS_CACHE_MISS
    }

    fn cache_result(&mut self, error: i32, stale: bool, stale_allowed: bool) -> bool {
        self.cache = error;
        self.finished = self.has_cache() && (!stale || stale_allowed);
        self.finished
    }

    fn allow_stale(
        &self,
        expired: i64,
        max_expired: i64,
        hits: i32,
        max_hits: i32,
        changes: i32,
        allow_other_network: bool,
    ) -> bool {
        self.cache == 0
            && (max_expired == 0 || expired <= max_expired)
            && (max_hits <= 0 || hits <= max_hits)
            && (changes <= 0 || allow_other_network)
    }

    fn discard_cache(&mut self) {
        self.cache = ERR_DNS_CACHE_MISS;
    }

    fn network_returned(&mut self, result: i32) -> bool {
        if result == ERR_IO_PENDING {
            return false;
        }
        // Synchronous network results bypass the async negative-result race.
        self.finished = true;
        true
    }

    fn network_finished(&mut self, result: i32, use_stale_on_nxdomain: bool) -> Completion {
        assert!(!self.finished);
        self.finished = true;
        if use_stale_on_nxdomain && result == ERR_NAME_NOT_RESOLVED && self.has_cache() {
            Completion { winner: Winner::Cache, result: self.cache }
        } else {
            Completion { winner: Winner::Network, result }
        }
    }

    fn timer_fired(&mut self, resolver_alive: bool) -> Completion {
        assert!(!self.finished);
        self.finished = true;
        Completion {
            winner: if resolver_alive { Winner::Cache } else { Winner::Cancelled },
            result: self.cache,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_nxdomain_and_cancellation_have_distinct_outcomes() {
        let mut race = new_race();
        assert!(!race.cache_result(0, true, false));
        assert!(race.allow_stale(10, 10, 1, 1, 1, true));
        assert!(!race.allow_stale(10, 10, 1, 1, 1, false));
        assert!(!race.network_returned(ERR_IO_PENDING));
        assert_eq!(race.network_finished(ERR_NAME_NOT_RESOLVED, true).winner, Winner::Cache);

        let mut race = new_race();
        race.cache_result(0, true, false);
        assert_eq!(race.timer_fired(false).winner, Winner::Cancelled);
    }
}
