// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Two-level No-Vary-Search cache recency index. Native maps retain their
//! URL/header keys and erase handles, and refer to this index by numeric IDs.

use std::collections::{BTreeSet, HashMap};

#[cxx::bridge(namespace = "net::cache_nvs")]
mod ffi {
    extern "Rust" {
        type Recency;
        fn new_recency(max_size: usize) -> Box<Recency>;
        fn reset_after_move(self: &Recency) -> Box<Recency>;
        fn configure(self: &mut Recency, max_size: usize, partition_size: usize, partitions: usize);
        fn size(self: &Recency) -> usize;
        fn max_size(self: &Recency) -> usize;
        fn register_partition(self: &mut Recency) -> usize;
        fn register_query(self: &mut Recency, partition: usize) -> usize;
        fn touch_partition(self: &mut Recency, partition: usize);
        fn touch_query(self: &mut Recency, partition: usize, query: usize);
        fn remove_partition(self: &mut Recency, partition: usize);
        fn remove_query(self: &mut Recency, partition: usize, query: usize);
        fn partition_victim(self: &Recency, partition: usize) -> usize;
        fn global_victim(self: &Recency) -> usize;
        fn partitions_oldest_first(self: &Recency) -> Vec<usize>;
        fn queries_oldest_first(self: &Recency, partition: usize) -> Vec<usize>;
    }
}

struct Partition {
    stamp: u64,
    stamps_by_query: HashMap<usize, u64>,
    recency: BTreeSet<(u64, usize)>,
}

pub struct Recency {
    sequence: u64,
    next_partition: usize,
    next_query: usize,
    partition_recency: BTreeSet<(u64, usize)>,
    partitions: HashMap<usize, Partition>,
    queries: usize,
    max_size: usize,
    max_partition_size: usize,
    max_partitions: usize,
}

fn new_recency(max_size: usize) -> Box<Recency> {
    Box::new(Recency {
        sequence: 0,
        next_partition: 0,
        next_query: 0,
        partition_recency: BTreeSet::new(),
        partitions: HashMap::new(),
        queries: 0,
        max_size,
        max_partition_size: max_size,
        max_partitions: max_size,
    })
}

impl Recency {
    fn reset_after_move(&self) -> Box<Recency> {
        let mut empty = new_recency(self.max_size);
        empty.configure(self.max_size, self.max_partition_size, self.max_partitions);
        empty
    }

    fn configure(&mut self, max_size: usize, partition_size: usize, partitions: usize) {
        self.max_size = max_size;
        self.max_partition_size =
            if partition_size == 0 { max_size } else { partition_size.min(max_size) };
        self.max_partitions = if partitions == 0 { max_size } else { partitions.min(max_size) };
    }

    fn size(&self) -> usize {
        self.queries
    }
    fn max_size(&self) -> usize {
        self.max_size
    }

    fn next_stamp(&mut self) -> u64 {
        self.sequence = self.sequence.checked_add(1).expect("cache recency exhausted");
        self.sequence
    }

    fn register_partition(&mut self) -> usize {
        self.next_partition = self.next_partition.checked_add(1).expect("partition IDs exhausted");
        let id = self.next_partition;
        let stamp = self.next_stamp();
        self.partition_recency.insert((stamp, id));
        self.partitions.insert(
            id,
            Partition { stamp, stamps_by_query: HashMap::new(), recency: BTreeSet::new() },
        );
        id
    }

    fn register_query(&mut self, partition: usize) -> usize {
        self.next_query = self.next_query.checked_add(1).expect("query IDs exhausted");
        let id = self.next_query;
        let stamp = self.next_stamp();
        let entry = self.partitions.get_mut(&partition).expect("unknown partition");
        entry.stamps_by_query.insert(id, stamp);
        entry.recency.insert((stamp, id));
        self.queries += 1;
        id
    }

    fn touch_partition(&mut self, partition: usize) {
        let stamp = self.next_stamp();
        let entry = self.partitions.get_mut(&partition).expect("unknown partition");
        self.partition_recency.remove(&(entry.stamp, partition));
        entry.stamp = stamp;
        self.partition_recency.insert((stamp, partition));
    }

    fn touch_query(&mut self, partition: usize, query: usize) {
        let stamp = self.next_stamp();
        let entry = self.partitions.get_mut(&partition).expect("unknown partition");
        let previous = entry.stamps_by_query.insert(query, stamp).expect("unknown query");
        entry.recency.remove(&(previous, query));
        entry.recency.insert((stamp, query));
    }

    fn remove_partition(&mut self, partition: usize) {
        let entry = self.partitions.remove(&partition).expect("unknown partition");
        assert!(entry.recency.is_empty());
        self.partition_recency.remove(&(entry.stamp, partition));
    }

    fn remove_query(&mut self, partition: usize, query: usize) {
        let entry = self.partitions.get_mut(&partition).expect("unknown partition");
        let stamp = entry.stamps_by_query.remove(&query).expect("unknown query");
        entry.recency.remove(&(stamp, query));
        self.queries -= 1;
    }

    fn partition_victim(&self, partition: usize) -> usize {
        let entry = &self.partitions[&partition];
        if entry.recency.len() > self.max_partition_size {
            entry.recency.first().expect("overfull partition is empty").1
        } else {
            0
        }
    }

    fn global_victim(&self) -> usize {
        if self.queries <= self.max_size && self.partitions.len() <= self.max_partitions {
            return 0;
        }
        let partition = self.partition_recency.first().expect("cache is empty").1;
        self.partitions[&partition]
            .recency
            .first()
            .expect("overfull cache has an empty partition")
            .1
    }

    fn partitions_oldest_first(&self) -> Vec<usize> {
        self.partition_recency.iter().map(|&(_, id)| id).collect()
    }

    fn queries_oldest_first(&self, partition: usize) -> Vec<usize> {
        self.partitions[&partition].recency.iter().map(|&(_, id)| id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_current_partition_and_then_whole_cache_by_partition_recency() {
        let mut index = new_recency(4);
        index.configure(4, 2, 1);
        let old = index.register_partition();
        let old_query = index.register_query(old);
        let new = index.register_partition();
        let newer_query = index.register_query(new);
        let least = index.register_query(new);
        index.register_query(new);
        index.touch_query(new, newer_query);
        assert_eq!(index.partition_victim(new), least);
        assert_eq!(index.global_victim(), old_query);
        index.remove_query(old, old_query);
        index.remove_partition(old);
        assert_eq!(index.global_victim(), 0);
    }

    #[test]
    fn moves_query_and_partition_independently() {
        let mut index = new_recency(3);
        let old = index.register_partition();
        let first = index.register_query(old);
        let second = index.register_query(old);
        let new = index.register_partition();
        let other = index.register_query(new);
        index.touch_partition(old);
        index.touch_query(old, first);
        assert_eq!(index.partitions_oldest_first(), [new, old]);
        assert_eq!(index.queries_oldest_first(old), [second, first]);
        assert_eq!(index.queries_oldest_first(new), [other]);
        assert_eq!(index.reset_after_move().size(), 0);
    }
}
