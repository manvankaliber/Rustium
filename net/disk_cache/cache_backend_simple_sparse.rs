// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! The Simple backend sparse extent index and incremental read/write plan.
//! Each returned step is owned, so there is no Rust borrow during file I/O.

use std::{
    collections::BTreeMap,
    ops::Bound::{Excluded, Unbounded},
};

#[cxx::bridge(namespace = "disk_cache::simple_sparse")]
mod ffi {
    #[derive(Clone, Copy)]
    struct Range {
        offset: u64,
        length: usize,
        crc: u32,
        file_offset: i64,
    }
    #[derive(Debug, PartialEq, Eq)]
    enum Action {
        End,
        Existing,
        Append,
    }
    struct Step {
        action: Action,
        range: Range,
        offset: usize,
        len: usize,
        progress: usize,
    }
    struct Available {
        start: u64,
        len: usize,
    }

    extern "Rust" {
        type SparseIndex;
        type Scan;
        fn new_sparse_index() -> Box<SparseIndex>;
        fn reset(self: &mut SparseIndex, tail: u64);
        fn insert(self: &mut SparseIndex, range: Range);
        fn update_crc(self: &mut SparseIndex, offset: u64, crc: u32);
        fn set_tail(self: &mut SparseIndex, tail: u64);
        fn tail(self: &SparseIndex) -> u64;
        fn advance_tail(self: &mut SparseIndex, bytes: usize);
        fn begin_scan(self: &SparseIndex, start: u64, length: usize, write: bool) -> Box<Scan>;
        fn next_step(self: &SparseIndex, scan: &mut Scan) -> Step;
        fn available(self: &SparseIndex, offset: u64, len: usize) -> Available;
        fn progress(self: &Scan) -> usize;
        fn appended(self: &Scan) -> usize;
    }
}

pub struct SparseIndex {
    ranges: BTreeMap<u64, ffi::Range>,
    tail: u64,
}

pub struct Scan {
    start: u64,
    length: usize,
    progress: usize,
    appended: usize,
    predecessor: Option<ffi::Range>,
    next: Option<u64>,
    write: bool,
}

fn new_sparse_index() -> Box<SparseIndex> {
    Box::new(SparseIndex { ranges: BTreeMap::new(), tail: 0 })
}

fn empty_range(offset: u64) -> ffi::Range {
    ffi::Range { offset, length: 0, crc: 0, file_offset: 0 }
}

impl SparseIndex {
    fn reset(&mut self, tail: u64) {
        self.ranges.clear();
        self.tail = tail;
    }

    fn insert(&mut self, range: ffi::Range) {
        self.ranges.entry(range.offset).or_insert(range);
    }

    fn update_crc(&mut self, offset: u64, crc: u32) {
        self.ranges.get_mut(&offset).expect("unknown sparse range").crc = crc;
    }

    fn set_tail(&mut self, tail: u64) {
        self.tail = tail;
    }
    fn tail(&self) -> u64 {
        self.tail
    }
    fn advance_tail(&mut self, bytes: usize) {
        self.tail = self.tail.wrapping_add(bytes as u64);
    }

    fn begin_scan(&self, start: u64, length: usize, write: bool) -> Box<Scan> {
        let predecessor = self.ranges.range(..start).next_back().map(|(_, r)| *r);
        let next = self.ranges.range(start..).next().map(|(&id, _)| id);
        Box::new(Scan { start, length, progress: 0, appended: 0, predecessor, next, write })
    }

    fn next_step(&self, scan: &mut Scan) -> ffi::Step {
        if let Some(range) = scan.predecessor.take() {
            if range.offset.checked_add(range.length as u64).expect("invalid sparse range")
                > scan.start
            {
                let offset =
                    usize::try_from(scan.start - range.offset).expect("invalid sparse offset");
                let len = scan.length.min(range.length - offset);
                return scan.existing(range, offset, len);
            }
        }

        let position = scan.start.wrapping_add(scan.progress as u64);
        let remaining = scan.length - scan.progress;
        if remaining > 0 {
            if let Some(key) = scan.next {
                let range = self.ranges[&key];
                if scan.write
                    && range.offset < scan.start.wrapping_add(scan.length as u64)
                    && position < range.offset
                {
                    return scan.append(position, (range.offset - position) as usize);
                }
                let should_use = if scan.write {
                    range.offset < scan.start.wrapping_add(scan.length as u64)
                } else {
                    range.offset == position
                };
                if should_use {
                    scan.next =
                        self.ranges.range((Excluded(key), Unbounded)).next().map(|(&id, _)| id);
                    return scan.existing(range, 0, remaining.min(range.length));
                }
            }
            if scan.write {
                return scan.append(position, remaining);
            }
        }

        ffi::Step {
            action: ffi::Action::End,
            range: empty_range(0),
            offset: 0,
            len: 0,
            progress: scan.progress,
        }
    }

    fn available(&self, offset: u64, len: usize) -> ffi::Available {
        let mut next = self.ranges.range(offset..).peekable();
        let limit = offset.wrapping_add(len as u64);
        let mut start = offset;
        let mut available = 0;
        if let Some((_, range)) = next.peek() {
            if range.offset < limit {
                start = range.offset;
            }
        }
        if start != offset || next.peek().is_none_or(|(_, range)| range.offset > offset) {
            if let Some((_, previous)) = self.ranges.range(..offset).next_back() {
                let end = previous.offset.wrapping_add(previous.length as u64);
                if end > offset {
                    start = offset;
                    available = end - offset;
                }
            }
        }
        while start.wrapping_add(available) < limit {
            let Some((_, range)) = next.next() else { break };
            if range.offset != start.wrapping_add(available) {
                break;
            }
            available = available.wrapping_add(range.length as u64);
        }
        ffi::Available { start, len: available.min(len as u64 - (start - offset)) as usize }
    }
}

impl Scan {
    fn progress(&self) -> usize {
        self.progress
    }
    fn appended(&self) -> usize {
        self.appended
    }

    fn existing(&mut self, range: ffi::Range, offset: usize, len: usize) -> ffi::Step {
        let progress = self.progress;
        self.progress += len;
        ffi::Step { action: ffi::Action::Existing, range, offset, len, progress }
    }

    fn append(&mut self, start: u64, len: usize) -> ffi::Step {
        let progress = self.progress;
        self.progress += len;
        self.appended += len;
        ffi::Step {
            action: ffi::Action::Append,
            range: empty_range(start),
            offset: 0,
            len,
            progress,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffi::Action;

    fn extent(offset: u64, len: usize) -> ffi::Range {
        ffi::Range { offset, length: len, crc: 0, file_offset: 64 }
    }

    #[test]
    fn read_stops_at_gap_while_range_search_can_start_after_gap() {
        let mut index = new_sparse_index();
        index.insert(extent(10, 4));
        index.insert(extent(14, 3));
        index.insert(extent(21, 8));
        let mut scan = index.begin_scan(11, 32, false);
        let first = index.next_step(&mut scan);
        assert_eq!((first.action, first.offset, first.len), (Action::Existing, 1, 3));
        assert_eq!(index.next_step(&mut scan).len, 3);
        assert_eq!(index.next_step(&mut scan).action, Action::End);
        let avail = index.available(18, 5);
        assert_eq!((avail.start, avail.len), (21, 2));
    }

    #[test]
    fn writes_insert_gaps_without_revisiting_new_extents() {
        let mut index = new_sparse_index();
        index.insert(extent(10, 4));
        index.insert(extent(20, 10));
        let mut scan = index.begin_scan(12, 12, true);
        assert_eq!(index.next_step(&mut scan).len, 2);
        let gap = index.next_step(&mut scan);
        assert_eq!((gap.action, gap.range.offset, gap.len), (Action::Append, 14, 6));
        index.insert(extent(gap.range.offset, gap.len));
        let existing = index.next_step(&mut scan);
        assert_eq!((existing.action, existing.range.offset, existing.len), (Action::Existing, 20, 4));
        assert_eq!(index.next_step(&mut scan).action, Action::End);
        assert_eq!((scan.progress(), scan.appended()), (12, 6));
    }
}
