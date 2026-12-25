// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::io::Write;

#[cxx::bridge(namespace = "net::cache_entries")]
mod ffi {
    struct KeyOptions {
        omit_credentials: bool,
        upload_identifier: i64,
        partitioned: bool,
        subframe: bool,
        cross_site_navigation: bool,
        include_url: bool,
    }

    #[repr(u8)]
    enum WorkItemOperation {
        CreateBackend,
        OpenOrCreate,
        Open,
        Create,
        Doom,
    }

    enum EntryCompletion {
        Forward,
        Activate,
        Discard,
        DoomAndDiscard,
        Restart,
    }

    enum QueuedEntryCompletion {
        Forward,
        CreateConflict,
        Restart,
    }

    enum QueuePhase {
        Idle,
        DoneHeaders,
        AddToEntry,
    }

    enum BodyQueueAction {
        Wait,
        Write,
        ConvertToReader,
        Read,
    }

    extern "Rust" {
        fn encode_key(options: KeyOptions, isolation_key: &[u8], url: &[u8]) -> Vec<u8>;
        fn resource_url_offset(key: &[u8]) -> usize;
        fn entry_completion(
            operation: WorkItemOperation,
            succeeded: bool,
            work_item_valid: bool,
            opened: bool,
        ) -> EntryCompletion;
        fn queued_entry_completion(
            completed: WorkItemOperation,
            queued: WorkItemOperation,
            succeeded: bool,
            active_entry: bool,
            restart_remaining: bool,
        ) -> QueuedEntryCompletion;
        fn queue_phase(
            has_done_headers: bool,
            can_add_writers: bool,
            has_add_to_entry: bool,
        ) -> QueuePhase;
        fn can_write_response_headers(
            owns_writable_headers: bool,
            is_match: bool,
            has_body_writers: bool,
            has_done_headers: bool,
            has_readers: bool,
        ) -> bool;
        fn can_start_body_writer(write_mode: bool, has_writers: bool, has_readers: bool) -> bool;
        fn body_queue_action(
            writing: bool,
            can_join: bool,
            write_mode: bool,
            partial: bool,
            has_readers: bool,
        ) -> BodyQueueAction;
    }
}

const PARTITION_PREFIX: &[u8] = b"_dk_";
const PARTITION_SEPARATOR: u8 = b' ';

fn encode_key(options: ffi::KeyOptions, isolation_key: &[u8], url: &[u8]) -> Vec<u8> {
    // credential_key/upload_identifier/[partition]url
    let mut key = Vec::new();
    let credentials = if options.omit_credentials { b'0' } else { b'1' };
    key.extend_from_slice(&[credentials, b'/']);
    write!(key, "{}/", options.upload_identifier).expect("writing to a Vec cannot fail");
    if options.partitioned {
        key.extend_from_slice(PARTITION_PREFIX);
        if options.subframe {
            key.extend_from_slice(b"s_");
        }
        if options.cross_site_navigation {
            key.extend_from_slice(b"cn_");
        }
        key.extend_from_slice(isolation_key);
        if options.include_url {
            key.push(PARTITION_SEPARATOR);
        }
    }
    if options.include_url {
        key.extend_from_slice(url);
    }
    key
}

fn resource_url_offset(key: &[u8]) -> usize {
    let Some(prefix_end) = key
        .iter()
        .enumerate()
        .filter(|&(_, &byte)| byte == b'/')
        .nth(1)
        .map(|(index, _)| index + 1)
    else {
        return usize::MAX;
    };

    if key[prefix_end..].starts_with(PARTITION_PREFIX) {
        // The serialized isolation key can contain spaces. A canonical request
        // URL has no unescaped spaces, so use the last separator in the key.
        return key
            .iter()
            .rposition(|&byte| byte == PARTITION_SEPARATOR)
            .map_or(usize::MAX, |index| index + 1);
    }
    prefix_end
}

fn entry_completion(
    operation: ffi::WorkItemOperation,
    succeeded: bool,
    work_item_valid: bool,
    opened: bool,
) -> ffi::EntryCompletion {
    use ffi::EntryCompletion as Action;
    if !succeeded {
        Action::Forward
    } else if operation == ffi::WorkItemOperation::Doom {
        Action::Restart
    } else if work_item_valid {
        Action::Activate
    } else if opened {
        Action::Discard
    } else {
        // A cancelled writer must not leave a newly created entry on disk.
        Action::DoomAndDiscard
    }
}

fn queued_entry_completion(
    completed: ffi::WorkItemOperation,
    queued: ffi::WorkItemOperation,
    succeeded: bool,
    active_entry: bool,
    restart_remaining: bool,
) -> ffi::QueuedEntryCompletion {
    use ffi::QueuedEntryCompletion as Action;
    use ffi::WorkItemOperation as Op;

    if restart_remaining || queued == Op::Doom || (succeeded && !active_entry) {
        return Action::Restart;
    }

    if succeeded {
        return if queued == Op::Create { Action::CreateConflict } else { Action::Forward };
    }

    // A failure only answers queued requests if the completed operation
    // attempted what those requests need. The first incompatible request and
    // all subsequent requests must retry in FIFO order.
    match (queued, completed) {
        (Op::Create, Op::Create | Op::OpenOrCreate) => Action::Forward,
        (Op::Create, _) => Action::Restart,
        (Op::OpenOrCreate, Op::Open | Op::Create) => Action::Restart,
        (_, Op::Create) => Action::Restart,
        _ => Action::Forward,
    }
}

fn queue_phase(
    has_done_headers: bool,
    can_add_writers: bool,
    has_add_to_entry: bool,
) -> ffi::QueuePhase {
    // A transaction that finished its headers phase entered the queue first.
    if has_done_headers && can_add_writers {
        ffi::QueuePhase::DoneHeaders
    } else if has_add_to_entry {
        ffi::QueuePhase::AddToEntry
    } else {
        ffi::QueuePhase::Idle
    }
}

fn can_write_response_headers(
    owns_writable_headers: bool,
    is_match: bool,
    has_body_writers: bool,
    has_done_headers: bool,
    has_readers: bool,
) -> bool {
    owns_writable_headers && (is_match || !(has_body_writers || has_done_headers || has_readers))
}

fn can_start_body_writer(write_mode: bool, has_writers: bool, has_readers: bool) -> bool {
    write_mode && !has_writers && !has_readers
}

fn body_queue_action(
    writing: bool,
    can_join: bool,
    write_mode: bool,
    partial: bool,
    has_readers: bool,
) -> ffi::BodyQueueAction {
    use ffi::BodyQueueAction as Action;
    // A blocked head of the queue must keep its place.
    if writing {
        if can_join {
            Action::Write
        } else {
            Action::Wait
        }
    } else if !write_mode {
        Action::Read
    } else if !partial {
        // A previous writer already completed the body.
        Action::ConvertToReader
    } else if has_readers {
        Action::Wait
    } else {
        Action::Write
    }
}
