// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::{
    collections::BTreeMap,
    ops::Bound::{Excluded, Unbounded},
};

// The cache format uses the native byte order and fixed-width records.
// The native I/O adapter asserts these sizes against the format structs.
const HEADER_SIZE: usize = 24;
const EOF_SIZE: i64 = 24;
const KEY_DIGEST_SIZE: i64 = 32;
const RANGE_HEADER_SIZE: usize = 32;
const HAS_CRC32: u32 = 1;
const HAS_KEY_DIGEST: u32 = 2;

#[cxx::bridge(namespace = "net::simple_synchronous_entry")]
mod ffi {
    enum HeaderStatus {
        Ok,
        ShortRead,
        BadMagic,
        BadVersion,
    }

    struct ParsedHeader {
        status: HeaderStatus,
        key_length: usize,
        key_hash: u32,
        size_with_key: usize,
    }

    enum EofStatus {
        Ok,
        BadMagic,
        BadSize,
    }

    struct OpenStreamLayout {
        stream_0_fits: bool,
        stream_0_extra: i32,
        stream_1_size: i64,
        stream_1_offset: i64,
        stream_1_eof_offset: i64,
        stream_1_read_size: usize,
    }

    struct DenseWriteLayout {
        pretruncate: bool,
        truncate: bool,
        data_size: i64,
    }

    enum PrefetchKind {
        None,
        Full,
        Trailer,
    }

    struct PrefetchPlan {
        kind: PrefetchKind,
        offset: u64,
        length: usize,
        eof_offset: i64,
    }

    struct PrefetchRange {
        found: bool,
        earliest: u64,
        buffer_offset: usize,
    }

    enum ScanResult {
        Ok,
        BadMagic,
        LengthOverflow,
        EndOverflow,
    }

    enum SparseWriteAction {
        Keep,
        Truncate,
        Overflow,
    }

    struct SparseTransfer {
        append: bool,
        whole_range: bool,
        range_offset: u64,
        range_length: usize,
        range_crc32: u32,
        range_header_offset: i64,
        file_offset: i64,
        buffer_offset: usize,
        length: usize,
    }

    struct AvailableRange {
        start: u64,
        length: usize,
    }

    extern "Rust" {
        fn stream_offset(key_length: usize, stream_1: i64, offset: i64, stream: i32) -> i64;
        fn eof_offset(key_length: usize, stream_1: i64, size: i64, stream: i32) -> i64;
        fn last_eof_offset(
            key_length: usize,
            stream_0: i64,
            stream_1: i64,
            size: i64,
            stream: i32,
        ) -> i64;
        fn file_size(
            key_length: usize,
            stream_0: i64,
            stream_1: i64,
            stream_2: i64,
            file: i32,
        ) -> i64;
        fn stream_2_size(key_length: usize, file_size: i64) -> i64;
        fn open_stream_layout(
            file_size: i64,
            key_length: usize,
            stream_0_size: u32,
            flags: u32,
        ) -> OpenStreamLayout;
        fn dense_write_layout(
            old_size: i64,
            offset: i64,
            length: i32,
            truncate: bool,
        ) -> DenseWriteLayout;

        fn parse_header(bytes: &[u8], magic: u64, version: u32) -> ParsedHeader;
        fn validate_eof(actual_magic: u64, format_magic: u64, stream_size: u32) -> EofStatus;
        fn eof_crc_matches(flags: u32, actual: u32, expected: u32) -> bool;
        fn choose_prefetch(file_size: u64, full: u32, trailer: u32) -> PrefetchPlan;
        fn prefetch_read_size(stream_size: i64, extra: i32) -> i32;
        fn prefetch_range(
            buffer_start: u64,
            buffer_len: usize,
            earliest: u64,
            offset: u64,
            length: usize,
        ) -> PrefetchRange;

        type SparseIndex;
        fn new_sparse_index(tail: u64) -> Box<SparseIndex>;
        fn reset(self: &mut SparseIndex, tail: u64);
        fn tail(self: &SparseIndex) -> u64;
        fn scanned_data_size(self: &SparseIndex) -> u64;
        fn scan_range(
            self: &mut SparseIndex,
            actual_magic: u64,
            format_magic: u64,
            offset: u64,
            length: u64,
            crc: u32,
        ) -> ScanResult;

        type SparseScan;
        fn begin_scan(
            self: &SparseIndex,
            offset: u64,
            length: usize,
            write: bool,
        ) -> Box<SparseScan>;
        fn next_transfer(
            self: &SparseIndex,
            scan: &mut SparseScan,
            out: &mut SparseTransfer,
        ) -> bool;
        fn progress(self: &SparseScan) -> usize;
        fn appended(self: &SparseScan) -> usize;
        fn available_range(self: &SparseIndex, offset: u64, length: usize) -> AvailableRange;
        fn sparse_write_action(current: u64, length: usize, limit: u64) -> SparseWriteAction;
        fn advance_tail(self: &mut SparseIndex, written: usize) -> u64;
        fn finish_append(
            self: &mut SparseIndex,
            offset: u64,
            length: usize,
            crc: u32,
            written: usize,
        );
        fn set_crc(self: &mut SparseIndex, offset: u64, crc: u32);
    }
}

use ffi::{
    AvailableRange, DenseWriteLayout, EofStatus, HeaderStatus, OpenStreamLayout, ParsedHeader,
    PrefetchKind, PrefetchPlan, PrefetchRange, ScanResult, SparseTransfer, SparseWriteAction,
};

fn header_size(key_length: usize) -> i64 {
    (HEADER_SIZE as i64).wrapping_add(key_length as i64)
}

fn stream_offset(key_length: usize, stream_1: i64, offset: i64, stream: i32) -> i64 {
    let key_length = i64::try_from(key_length).expect("cache key length exceeds i64");
    let start = (HEADER_SIZE as i64).wrapping_add(key_length);
    if stream == 0 {
        start.wrapping_add(stream_1).wrapping_add(EOF_SIZE).wrapping_add(offset)
    } else {
        start.wrapping_add(offset)
    }
}

fn eof_offset(key_length: usize, stream_1: i64, size: i64, stream: i32) -> i64 {
    let end = stream_offset(key_length, stream_1, size, stream);
    if stream == 0 {
        end.wrapping_add(KEY_DIGEST_SIZE)
    } else {
        end
    }
}

fn last_eof_offset(key_length: usize, stream_0: i64, stream_1: i64, size: i64, stream: i32) -> i64 {
    if stream == 1 {
        eof_offset(key_length, stream_1, stream_0, 0)
    } else {
        eof_offset(key_length, stream_1, size, stream)
    }
}

fn file_size(key_length: usize, stream_0: i64, stream_1: i64, stream_2: i64, file: i32) -> i64 {
    let data_size = if file == 0 {
        stream_0.wrapping_add(stream_1).wrapping_add(KEY_DIGEST_SIZE).wrapping_add(EOF_SIZE)
    } else {
        stream_2
    };
    header_size(key_length).wrapping_add(data_size).wrapping_add(EOF_SIZE)
}

fn stream_2_size(key_length: usize, file_size: i64) -> i64 {
    file_size.wrapping_sub(header_size(key_length)).wrapping_sub(EOF_SIZE)
}

fn open_stream_layout(
    file_size: i64,
    key_length: usize,
    stream_0_size: u32,
    flags: u32,
) -> OpenStreamLayout {
    // Older entries can omit the key digest. The footer tells us whether
    // those bytes need to be removed from the inferred stream 1 size.
    let stream_0_size = i64::from(stream_0_size);
    let stream_0_extra = if flags & HAS_KEY_DIGEST != 0 { KEY_DIGEST_SIZE } else { 0 };
    let stream_1_offset = header_size(key_length);
    let stream_1_size = file_size
        .wrapping_sub(stream_1_offset)
        .wrapping_sub(2 * EOF_SIZE)
        .wrapping_sub(stream_0_size)
        .wrapping_sub(stream_0_extra);
    let stream_1_size = if (0..=file_size).contains(&stream_1_size) { stream_1_size } else { -1 };
    OpenStreamLayout {
        stream_0_fits: stream_0_size <= file_size,
        stream_0_extra: stream_0_extra as i32,
        stream_1_size,
        stream_1_offset,
        stream_1_eof_offset: stream_1_offset.wrapping_add(stream_1_size),
        stream_1_read_size: stream_1_size.wrapping_add(EOF_SIZE) as usize,
    }
}

fn dense_write_layout(old_size: i64, offset: i64, length: i32, truncate: bool) -> DenseWriteLayout {
    let end = offset.wrapping_add(i64::from(length));
    let pretruncate = end > old_size;
    let truncate = truncate || (length <= 0 && pretruncate);
    DenseWriteLayout {
        pretruncate,
        truncate,
        data_size: if truncate { end } else { old_size.max(end) },
    }
}

fn parse_header(bytes: &[u8], magic: u64, version: u32) -> ParsedHeader {
    let mut result = ParsedHeader {
        status: HeaderStatus::ShortRead,
        key_length: 0,
        key_hash: 0,
        size_with_key: 0,
    };
    if bytes.len() < HEADER_SIZE {
        return result;
    }
    if u64::from_ne_bytes(bytes[..8].try_into().unwrap()) != magic {
        result.status = HeaderStatus::BadMagic;
        return result;
    }
    if u32::from_ne_bytes(bytes[8..12].try_into().unwrap()) != version {
        result.status = HeaderStatus::BadVersion;
        return result;
    }
    result.status = HeaderStatus::Ok;
    result.key_length = u32::from_ne_bytes(bytes[12..16].try_into().unwrap()) as usize;
    result.key_hash = u32::from_ne_bytes(bytes[16..20].try_into().unwrap());
    result.size_with_key = HEADER_SIZE.wrapping_add(result.key_length);
    result
}

fn validate_eof(actual_magic: u64, format_magic: u64, stream_size: u32) -> EofStatus {
    if actual_magic != format_magic {
        EofStatus::BadMagic
    } else if stream_size > i32::MAX as u32 {
        EofStatus::BadSize
    } else {
        EofStatus::Ok
    }
}

fn eof_crc_matches(flags: u32, actual: u32, expected: u32) -> bool {
    flags & HAS_CRC32 == 0 || actual == expected
}

fn choose_prefetch(file_size: u64, full: u32, trailer: u32) -> PrefetchPlan {
    let (kind, length) = if file_size <= u64::from(full.max(trailer)) {
        (PrefetchKind::Full, file_size)
    } else if trailer > 0 {
        (PrefetchKind::Trailer, u64::from(trailer))
    } else {
        (PrefetchKind::None, 0)
    };
    PrefetchPlan {
        kind,
        offset: file_size - length,
        length: length as usize,
        eof_offset: file_size.wrapping_sub(EOF_SIZE as u64) as i64,
    }
}

fn prefetch_read_size(stream_size: i64, extra: i32) -> i32 {
    if stream_size < 0 || extra < 0 {
        return -1;
    }
    stream_size.checked_add(i64::from(extra)).and_then(|n| i32::try_from(n).ok()).unwrap_or(-1)
}

fn prefetch_range(
    buffer_start: u64,
    buffer_len: usize,
    earliest: u64,
    offset: u64,
    length: usize,
) -> PrefetchRange {
    let Some(end) = offset.checked_add(length as u64) else {
        return PrefetchRange { found: false, earliest, buffer_offset: 0 };
    };
    let found = offset >= buffer_start && end <= buffer_start.wrapping_add(buffer_len as u64);
    PrefetchRange {
        found,
        earliest: earliest.min(offset),
        buffer_offset: if found { (offset - buffer_start) as usize } else { 0 },
    }
}

struct SparseRange {
    length: usize,
    crc32: u32,
    file_offset: u64,
}

impl SparseRange {
    fn transfer(
        &self,
        range_offset: u64,
        offset_in_range: usize,
        length: usize,
        buffer_offset: usize,
    ) -> SparseTransfer {
        SparseTransfer {
            append: false,
            whole_range: offset_in_range == 0 && length == self.length,
            range_offset,
            range_length: self.length,
            range_crc32: self.crc32,
            range_header_offset: self.file_offset.wrapping_sub(RANGE_HEADER_SIZE as u64) as i64,
            file_offset: self.file_offset.wrapping_add(offset_in_range as u64) as i64,
            buffer_offset,
            length,
        }
    }
}

struct SparseIndex {
    ranges: BTreeMap<u64, SparseRange>,
    tail: u64,
    scanned_data_size: u64,
}

fn new_sparse_index(tail: u64) -> Box<SparseIndex> {
    Box::new(SparseIndex { ranges: BTreeMap::new(), tail, scanned_data_size: 0 })
}

fn sparse_write_action(current: u64, length: usize, limit: u64) -> SparseWriteAction {
    match current.checked_add(length as u64) {
        None => SparseWriteAction::Overflow,
        Some(size) if size > limit => SparseWriteAction::Truncate,
        Some(_) => SparseWriteAction::Keep,
    }
}

// Keep range IDs instead of borrowing the index across CacheFile calls.
// Remember the next original range so newly appended gaps are not visited.
struct SparseScan {
    start: u64,
    length: usize,
    progress: usize,
    appended: usize,
    predecessor: Option<u64>,
    next: Option<u64>,
    write: bool,
}

impl SparseScan {
    fn progress(&self) -> usize {
        self.progress
    }

    fn appended(&self) -> usize {
        self.appended
    }

    fn existing(&mut self, start: u64, range: &SparseRange, skip: usize) -> SparseTransfer {
        let length = (self.length - self.progress).min(range.length - skip);
        let transfer = range.transfer(start, skip, length, self.progress);
        self.progress += length;
        transfer
    }

    fn append(&mut self, start: u64, length: usize) -> SparseTransfer {
        let transfer = SparseTransfer {
            append: true,
            whole_range: true,
            range_offset: start,
            range_length: length,
            range_crc32: 0,
            range_header_offset: 0,
            file_offset: 0,
            buffer_offset: self.progress,
            length,
        };
        self.progress += length;
        self.appended += length;
        transfer
    }
}

impl SparseIndex {
    fn reset(&mut self, tail: u64) {
        self.ranges.clear();
        self.tail = tail;
        self.scanned_data_size = 0;
    }

    fn tail(&self) -> u64 {
        self.tail
    }

    fn scanned_data_size(&self) -> u64 {
        self.scanned_data_size
    }

    fn scan_range(
        &mut self,
        actual_magic: u64,
        format_magic: u64,
        offset: u64,
        length: u64,
        crc: u32,
    ) -> ScanResult {
        if actual_magic != format_magic {
            return ScanResult::BadMagic;
        }
        let Ok(payload_length) = usize::try_from(length) else {
            return ScanResult::LengthOverflow;
        };
        if offset.checked_add(length).is_none() {
            return ScanResult::EndOverflow;
        }
        let file_offset = self.tail.wrapping_add(RANGE_HEADER_SIZE as u64);
        self.ranges.entry(offset).or_insert(SparseRange {
            length: payload_length,
            crc32: crc,
            file_offset,
        });
        // Even a duplicate offset contributes to the scanned size and tail.
        self.tail = self.tail.wrapping_add(RANGE_HEADER_SIZE.wrapping_add(payload_length) as u64);
        self.scanned_data_size = self.scanned_data_size.wrapping_add(length);
        ScanResult::Ok
    }

    fn advance_tail(&mut self, written: usize) -> u64 {
        self.tail = self.tail.wrapping_add(written as u64);
        self.tail
    }

    fn finish_append(&mut self, offset: u64, length: usize, crc: u32, written: usize) {
        let file_offset = self.tail;
        self.advance_tail(written);
        self.ranges.entry(offset).or_insert(SparseRange { length, crc32: crc, file_offset });
    }

    fn set_crc(&mut self, offset: u64, crc: u32) {
        self.ranges.get_mut(&offset).unwrap().crc32 = crc;
    }

    fn predecessor(&self, offset: u64) -> Option<(u64, &SparseRange)> {
        self.ranges.range(..offset).next_back().map(|(&start, range)| (start, range))
    }

    fn begin_scan(&self, offset: u64, length: usize, write: bool) -> Box<SparseScan> {
        Box::new(SparseScan {
            start: offset,
            length,
            progress: 0,
            appended: 0,
            predecessor: self.predecessor(offset).map(|(start, _)| start),
            next: self.ranges.range(offset..).next().map(|(&start, _)| start),
            write,
        })
    }

    fn next_transfer(&self, scan: &mut SparseScan, out: &mut SparseTransfer) -> bool {
        let remaining = scan.length - scan.progress;
        if remaining == 0 {
            return false;
        }
        if let Some(start) = scan.predecessor.take() {
            let range = &self.ranges[&start];
            if start.checked_add(range.length as u64).expect("invalid sparse range") > scan.start {
                let skip = (scan.start - start) as usize;
                *out = scan.existing(start, range, skip);
                return true;
            }
        }

        let position = scan.start.wrapping_add(scan.progress as u64);
        if let Some(start) = scan.next {
            let in_range = if scan.write {
                start < scan.start.wrapping_add(scan.length as u64)
            } else {
                start == position
            };
            if in_range {
                if position < start {
                    *out = scan.append(position, (start - position) as usize);
                    return true;
                }
                scan.next =
                    self.ranges.range((Excluded(start), Unbounded)).next().map(|(&next, _)| next);
                *out = scan.existing(start, &self.ranges[&start], 0);
                return true;
            }
        }
        if scan.write {
            *out = scan.append(position, remaining);
            return true;
        }
        false
    }

    fn available_range(&self, offset: u64, length: usize) -> AvailableRange {
        let request_end = offset.wrapping_add(length as u64);
        let mut ranges = self.ranges.range(offset..).peekable();
        let next_start = ranges.peek().map(|&(start, _)| *start);
        let mut start = next_start.filter(|&start| start < request_end).unwrap_or(offset);
        let mut available = 0;
        if next_start != Some(offset) {
            if let Some((previous, range)) = self.predecessor(offset) {
                let end = previous.wrapping_add(range.length as u64);
                if end > offset {
                    start = offset;
                    available = end - offset;
                }
            }
        }
        for (&next, range) in ranges {
            let end = start.wrapping_add(available);
            if end >= request_end || next != end {
                break;
            }
            available = available.wrapping_add(range.length as u64);
        }
        AvailableRange { start, length: available.min(length as u64 - (start - offset)) as usize }
    }
}
