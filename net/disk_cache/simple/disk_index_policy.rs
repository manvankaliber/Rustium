// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::disk_index_policy")]
mod ffi {
    enum RecoveryAction {
        Ignore,
        Delete,
        InvalidHash,
        Index,
    }

    struct RecoveryFile {
        action: RecoveryAction,
        hash: u64,
    }

    struct RecoveredEntry {
        size: u32,
        last_used: i64,
        invalid_file_size: bool,
    }

    extern "Rust" {
        fn valid_index_metadata(
            magic: u64,
            expected_magic: u64,
            version: u32,
            min_version: u32,
            max_version: u32,
            entry_count: u64,
            reason: u32,
            reason_limit: u32,
        ) -> bool;
        fn valid_index_file_size(length: i64, bytes_per_entry: u64) -> bool;
        fn is_fresh(cache_modified: i64, index_snapshot: i64) -> bool;
        fn stale_quality(missed: i32, extra: i32) -> u8;
        fn classify_file(file_name: &CxxString) -> RecoveryFile;
        fn recover_entry(
            file_size: i64,
            previous_size: u64,
            last_accessed: i64,
            last_modified: i64,
        ) -> RecoveredEntry;
    }
}

use ffi::{RecoveredEntry, RecoveryAction, RecoveryFile};

// Bound the amount of data read from a possibly corrupt index.
const MAX_INDEX_ENTRIES: u64 = 1_000_000;
// Keep an invalid entry visible for normal eviction. Its size can be
// corrected or the entry discarded when the file is opened.
const INVALID_RECOVERY_SIZE: u32 = 32_768;

fn valid_index_metadata(
    magic: u64,
    expected_magic: u64,
    version: u32,
    min_version: u32,
    max_version: u32,
    entry_count: u64,
    reason: u32,
    reason_limit: u32,
) -> bool {
    entry_count <= MAX_INDEX_ENTRIES
        && magic == expected_magic
        && (min_version..=max_version).contains(&version)
        && reason < reason_limit
}

fn valid_index_file_size(length: i64, bytes_per_entry: u64) -> bool {
    length >= 0 && length as u64 <= MAX_INDEX_ENTRIES * bytes_per_entry
}

fn is_fresh(cache_modified: i64, index_snapshot: i64) -> bool {
    cache_modified <= index_snapshot
}

fn stale_quality(missed: i32, extra: i32) -> u8 {
    u8::from(missed > 0) | (u8::from(extra > 0) << 1)
}

fn classify_file(file_name: &cxx::CxxString) -> RecoveryFile {
    let name = file_name.as_bytes();
    if name.starts_with(b"todelete_") {
        return RecoveryFile { action: RecoveryAction::Delete, hash: 0 };
    }
    if name.len() != 18 {
        return RecoveryFile { action: RecoveryAction::Ignore, hash: 0 };
    }

    // The historical hexadecimal parser accepts an optional plus and 0x
    // prefix within the 16-byte field. The final two bytes are opaque.
    let hash = &name[..16];
    let hash = hash.strip_prefix(b"+").unwrap_or(hash);
    let hash = hash.strip_prefix(b"0x").or_else(|| hash.strip_prefix(b"0X")).unwrap_or(hash);
    let value = std::str::from_utf8(hash).ok().and_then(|digits| {
        if digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            u64::from_str_radix(digits, 16).ok()
        } else {
            None
        }
    });
    match value {
        Some(hash) => RecoveryFile { action: RecoveryAction::Index, hash },
        None => RecoveryFile { action: RecoveryAction::InvalidHash, hash: 0 },
    }
}

fn recover_entry(
    file_size: i64,
    previous_size: u64,
    last_accessed: i64,
    last_modified: i64,
) -> RecoveredEntry {
    let file_size = u32::try_from(file_size);
    let invalid_file_size = file_size.is_err();
    // Recover the entry even with a bad size. Sum the raw file length with
    // the already rounded bytes from preceding files, then round in metadata.
    let size = file_size
        .ok()
        .and_then(|size| u32::try_from(previous_size).ok()?.checked_add(size))
        .unwrap_or(INVALID_RECOVERY_SIZE);
    RecoveredEntry {
        size,
        last_used: if last_accessed == 0 { last_modified } else { last_accessed },
        invalid_file_size,
    }
}
