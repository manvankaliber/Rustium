// Copyright 2025 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::collections::{BTreeSet, HashMap};

#[cxx::bridge(namespace = "net::no_vary_search_cache")]
mod ffi {
    #[derive(Clone, Copy)]
    struct TimedEntry {
        id: usize,
        update_time: i64,
    }

    struct SnapshotPartition {
        id: usize,
        entry_count: usize,
        has_empty_bucket: bool,
    }

    enum FileHeader {
        kValid,
        kStale,
        kTooShort,
        kBadMagic,
    }

    // These discriminants are part of the journal format.
    #[repr(u32)]
    enum JournalKind {
        kInsert = 0,
        kErase = 1,
    }

    struct JournalFrame {
        offset: usize,
        size: usize,
        kind: JournalKind,
    }

    struct JournalBatch {
        frames: Vec<JournalFrame>,
        consumed: usize,
        malformed: bool,
    }

    enum Recovery {
        kStartJournal,
        kWriteSnapshot,
        kCorruptJournal,
        kCorruptJournalEntry,
    }

    extern "Rust" {
        type CachePolicy;
        fn new_policy(
            max_size: usize,
            partition_entries: usize,
            partitions: usize,
        ) -> Box<CachePolicy>;
        fn empty_like(self: &CachePolicy) -> Box<CachePolicy>;
        fn size(self: &CachePolicy) -> usize;
        fn max_size(self: &CachePolicy) -> usize;
        fn record_insert(self: &mut CachePolicy, partition: usize, previous: usize, entry: usize);
        fn select_and_touch(
            self: &mut CachePolicy,
            partition: usize,
            candidates: &[TimedEntry],
        ) -> usize;
        fn remove_entry(self: &mut CachePolicy, entry: usize);
        fn clear_in_time_range(
            self: &mut CachePolicy,
            candidates: &[TimedEntry],
            begin: i64,
            end: i64,
        ) -> Vec<usize>;
        fn evict_after_insert(self: &mut CachePolicy, partition: usize) -> Vec<usize>;
        fn resize(
            self: &mut CachePolicy,
            max_size: usize,
            partition_entries: usize,
            partitions: usize,
        ) -> Vec<usize>;
        fn entries_in_merge_order(self: &CachePolicy) -> Vec<usize>;
        fn valid_snapshot_sizes(size: i32, max_size: i32) -> bool;
        fn restore(
            self: &mut CachePolicy,
            size: usize,
            partitions: &[SnapshotPartition],
            entries: &[TimedEntry],
        ) -> bool;

        fn file_header(bytes: &[u8], magic: u32, stale: bool) -> FileHeader;
        fn frame_record(pickle: &[u8]) -> Vec<u8>;
        fn should_snapshot(journal_size: usize, snapshot_size: usize, minimum: usize) -> bool;
        fn journal_batch(bytes: &[u8]) -> JournalBatch;
        fn recovery_after_replay(replayed: usize, had_error: bool) -> Recovery;
    }
}

use ffi::{
    FileHeader, JournalBatch, JournalFrame, JournalKind, Recovery, SnapshotPartition, TimedEntry,
};

#[derive(Clone, Copy)]
struct Limits {
    entries: usize,
    partition_entries: usize,
    partitions: usize,
}

impl Limits {
    fn new(entries: usize, partition_entries: usize, partitions: usize) -> Self {
        let clamp = |limit| if limit == 0 { entries } else { entries.min(limit) };
        Self { entries, partition_entries: clamp(partition_entries), partitions: clamp(partitions) }
    }
}

#[derive(Default)]
struct Partition {
    rank: u64,
    entries: BTreeSet<(u64, usize)>,
    // Legacy snapshots can contain empty nested maps. Removing the last
    // query from such a partition does not prune those maps.
    has_empty_bucket: bool,
}

struct EntryLocation {
    partition: usize,
    rank: u64,
}

// Recency is independent of update time during live traffic. The order sets
// store oldest first, and removing or touching an entry does not scan them.
pub struct CachePolicy {
    limits: Limits,
    rank: u64,
    partitions: HashMap<usize, Partition>,
    partition_order: BTreeSet<(u64, usize)>,
    entries: HashMap<usize, EntryLocation>,
}

fn new_policy(max_size: usize, partition_entries: usize, partitions: usize) -> Box<CachePolicy> {
    Box::new(CachePolicy::new(Limits::new(max_size, partition_entries, partitions)))
}

impl CachePolicy {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            rank: 0,
            partitions: HashMap::new(),
            partition_order: BTreeSet::new(),
            entries: HashMap::new(),
        }
    }

    fn empty_like(&self) -> Box<CachePolicy> {
        Box::new(Self::new(self.limits))
    }

    fn size(&self) -> usize {
        self.entries.len()
    }

    fn max_size(&self) -> usize {
        self.limits.entries
    }

    fn next_rank(&mut self) -> u64 {
        self.rank = self.rank.checked_add(1).expect("cache recency counter overflow");
        self.rank
    }

    fn touch_partition(&mut self, id: usize) {
        if self.partition_order.last().is_some_and(|&(_, recent)| recent == id) {
            return;
        }
        let rank = self.next_rank();
        let partition = self.partitions.entry(id).or_default();
        self.partition_order.remove(&(partition.rank, id));
        partition.rank = rank;
        self.partition_order.insert((rank, id));
    }

    fn add_entry(&mut self, partition: usize, entry: usize) {
        let rank = self.next_rank();
        let group = self.partitions.get_mut(&partition).expect("partition exists");
        group.entries.insert((rank, entry));
        self.entries.insert(entry, EntryLocation { partition, rank });
    }

    fn unlink_entry(&mut self, entry: usize) -> usize {
        let EntryLocation { partition, rank } = self.entries.remove(&entry).expect("entry exists");
        let group = self.partitions.get_mut(&partition).expect("partition exists");
        group.entries.remove(&(rank, entry));
        partition
    }

    fn record_insert(&mut self, partition: usize, previous: usize, entry: usize) {
        self.touch_partition(partition);
        if previous == entry
            && self.partitions[&partition]
                .entries
                .last()
                .is_some_and(|&(_, recent)| recent == entry)
        {
            return;
        }
        if previous != 0 {
            self.unlink_entry(previous);
        }
        self.add_entry(partition, entry);
    }

    fn select_and_touch(&mut self, partition: usize, candidates: &[TimedEntry]) -> usize {
        let mut best = candidates.first().expect("at least one candidate");
        for candidate in &candidates[1..] {
            // Strict comparison keeps the first match on equal update times.
            if candidate.update_time > best.update_time {
                best = candidate;
            }
        }
        self.record_insert(partition, best.id, best.id);
        best.id
    }

    fn remove_entry(&mut self, entry: usize) {
        let id = self.unlink_entry(entry);
        let partition = &self.partitions[&id];
        if partition.entries.is_empty() && !partition.has_empty_bucket {
            self.partition_order.remove(&(partition.rank, id));
            self.partitions.remove(&id);
        }
    }

    fn clear_in_time_range(
        &mut self,
        candidates: &[TimedEntry],
        begin: i64,
        end: i64,
    ) -> Vec<usize> {
        let mut removed = Vec::new();
        for entry in candidates {
            if (begin == 0 || begin <= entry.update_time)
                && (end == i64::MAX || entry.update_time < end)
            {
                self.remove_entry(entry.id);
                removed.push(entry.id);
            }
        }
        removed
    }

    fn evict_oldest(&mut self, partition: usize, evicted: &mut Vec<usize>) {
        let &(_, entry) = self.partitions[&partition].entries.first().expect("nonempty partition");
        self.remove_entry(entry);
        evicted.push(entry);
    }

    fn trim_partition(&mut self, partition: usize, evicted: &mut Vec<usize>) {
        while self.partitions[&partition].entries.len() > self.limits.partition_entries {
            self.evict_oldest(partition, evicted);
        }
    }

    fn trim_cache(&mut self, evicted: &mut Vec<usize>) {
        while self.size() > self.limits.entries || self.partitions.len() > self.limits.partitions {
            let &(_, partition) = self.partition_order.first().expect("nonempty cache");
            self.evict_oldest(partition, evicted);
        }
    }

    fn evict_after_insert(&mut self, partition: usize) -> Vec<usize> {
        let mut evicted = Vec::new();
        self.trim_partition(partition, &mut evicted);
        self.trim_cache(&mut evicted);
        evicted
    }

    fn resize(
        &mut self,
        max_size: usize,
        partition_entries: usize,
        partitions: usize,
    ) -> Vec<usize> {
        self.limits = Limits::new(max_size, partition_entries, partitions);
        // The per-partition limit is positive, so this pass cannot remove
        // a partition or change partition recency.
        let overfull: Vec<_> = self
            .partition_order
            .iter()
            .filter_map(|&(_, id)| {
                (self.partitions[&id].entries.len() > self.limits.partition_entries).then_some(id)
            })
            .collect();
        let mut evicted = Vec::new();
        for id in overfull {
            self.trim_partition(id, &mut evicted);
        }
        self.trim_cache(&mut evicted);
        evicted
    }

    fn entries_in_merge_order(&self) -> Vec<usize> {
        self.partition_order
            .iter()
            .flat_map(|&(_, id)| self.partitions[&id].entries.iter().map(|&(_, entry)| entry))
            .collect()
    }

    fn restore(
        &mut self,
        size: usize,
        partitions: &[SnapshotPartition],
        entries: &[TimedEntry],
    ) -> bool {
        if entries.len() != size {
            return false;
        }
        let mut offset = 0;
        let mut partition_times = Vec::with_capacity(partitions.len());
        let mut query_times = Vec::new();
        for partition in partitions {
            let end = offset + partition.entry_count;
            query_times.clear();
            query_times.extend_from_slice(&entries[offset..end]);
            offset = end;
            // Stable sorting preserves traversal order for equal timestamps,
            // matching the order of the former multimap-based reconstruction.
            query_times.sort_by_key(|entry| entry.update_time);
            let latest = query_times.last().map_or(0, |entry| entry.update_time);
            partition_times.push((latest, partition.id));
            self.partitions.entry(partition.id).or_default().has_empty_bucket =
                partition.has_empty_bucket;
            for entry in &query_times {
                self.add_entry(partition.id, entry.id);
            }
        }
        partition_times.sort_by_key(|&(time, _)| time);
        for (_, id) in partition_times {
            self.touch_partition(id);
        }
        true
    }
}

fn valid_snapshot_sizes(size: i32, max_size: i32) -> bool {
    size >= 0 && max_size > 0 && size <= max_size
}

fn file_header(bytes: &[u8], magic: u32, stale: bool) -> FileHeader {
    if stale {
        return FileHeader::kStale;
    }
    match bytes.first_chunk::<4>() {
        None => FileHeader::kTooShort,
        Some(header) if u32::from_be_bytes(*header) == magic => FileHeader::kValid,
        Some(_) => FileHeader::kBadMagic,
    }
}

fn frame_record(pickle: &[u8]) -> Vec<u8> {
    let len = u32::try_from(pickle.len()).expect("Pickle fits in a journal record");
    let mut record = Vec::with_capacity(4 + pickle.len());
    record.extend_from_slice(&len.to_le_bytes());
    record.extend_from_slice(pickle);
    record
}

fn should_snapshot(journal_size: usize, snapshot_size: usize, minimum: usize) -> bool {
    journal_size > snapshot_size.max(minimum)
}

fn pickle_kind(pickle: &[u8]) -> Option<JournalKind> {
    // The Pickle payload size and type use native endianness. The outer
    // journal length is always little-endian. Honor PickleIterator::WithData's
    // allowance for aligned headers longer than the leading length field.
    let payload_size = u32::from_ne_bytes(*pickle.first_chunk::<4>()?) as usize;
    let header_size = pickle.len().checked_sub(payload_size)?;
    if header_size < 4 || header_size % 4 != 0 {
        return None;
    }
    match u32::from_ne_bytes(*pickle[header_size..].first_chunk::<4>()?) {
        0 => Some(JournalKind::kInsert),
        1 => Some(JournalKind::kErase),
        _ => None,
    }
}

fn next_frame(bytes: &[u8], consumed: usize) -> Option<JournalFrame> {
    let len = u32::from_le_bytes(*bytes[consumed..].first_chunk::<4>()?) as usize;
    let offset = consumed + 4;
    let pickle = bytes[offset..].get(..len)?;
    let kind = pickle_kind(pickle)?;
    Some(JournalFrame { offset, size: len, kind })
}

fn journal_batch(bytes: &[u8]) -> JournalBatch {
    // Bound the lookahead before native Pickle validation. A corrupt payload
    // near the beginning of a large file should not allocate for its suffix.
    const MAX_FRAMES: usize = 128;
    let mut batch = JournalBatch { frames: Vec::new(), consumed: 0, malformed: false };
    while batch.consumed < bytes.len() && batch.frames.len() < MAX_FRAMES {
        let Some(frame) = next_frame(bytes, batch.consumed) else {
            batch.malformed = true;
            break;
        };
        batch.consumed = frame.offset + frame.size;
        batch.frames.push(frame);
    }
    batch
}

fn recovery_after_replay(replayed: usize, had_error: bool) -> Recovery {
    match (replayed == 0, had_error) {
        (true, false) => Recovery::kStartJournal,
        (true, true) => Recovery::kCorruptJournal,
        (false, false) => Recovery::kWriteSnapshot,
        (false, true) => Recovery::kCorruptJournalEntry,
    }
}
