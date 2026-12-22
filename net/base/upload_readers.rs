// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::upload_readers")]
mod ffi {
    enum FileAction {
        Done,
        Open,
        Seek,
        GetInfo,
        ValidateInfo,
        OpenFailed,
        SeekFailed,
        GetInfoFailed,
    }

    struct FileStep {
        action: FileAction,
        result: i32,
    }

    enum ElementAction {
        Skip,
        Done,
        Read,
    }

    struct UploadSize {
        bytes: u64,
        valid: bool,
    }

    extern "Rust" {
        type FileReaderState;
        fn new_file_reader_state(
            offset: u64,
            length: u64,
            file_changed: i32,
        ) -> Box<FileReaderState>;
        fn clear_file_lengths(self: &mut FileReaderState);
        fn begin_file_init(self: &mut FileReaderState, has_file: bool) -> bool;
        fn file_content_length(self: &FileReaderState, override_length: u64) -> u64;
        fn file_bytes_remaining(self: &FileReaderState) -> u64;
        fn begin_file_read(self: &mut FileReaderState, buffer_length: i32) -> i32;
        // Called with a synchronous or asynchronous completion, never pending.
        fn advance_file(self: &mut FileReaderState, result: i32) -> FileStep;
        fn complete_file_info(
            self: &mut FileReaderState,
            size: i64,
            modification_delta_us: i64,
            override_length: u64,
        ) -> i32;

        type ElementsReaderState;
        fn new_elements_reader_state() -> Box<ElementsReaderState>;
        fn reset_elements(self: &mut ElementsReaderState);
        fn next_element_index(self: &ElementsReaderState, count: usize) -> usize;
        fn select_element_read(
            self: &mut ElementsReaderState,
            remaining: u64,
            available: i32,
        ) -> ElementAction;
        fn complete_element_read(self: &mut ElementsReaderState, result: i32) -> bool;
        fn elements_read_result(self: &ElementsReaderState, consumed: i32) -> i32;
        fn add_element_size(total: &mut UploadSize, length: u64);
    }
}

#[derive(PartialEq, Eq)]
enum FileState {
    Idle,
    Open,
    OpenComplete,
    Seek,
    SeekComplete,
    InfoComplete,
    ReadComplete,
}

struct FileReaderState {
    offset: u64,
    length: u64,
    file_changed: i32,
    content_length: u64,
    bytes_remaining: u64,
    next: FileState,
    restart: bool,
}

fn new_file_reader_state(offset: u64, length: u64, file_changed: i32) -> Box<FileReaderState> {
    Box::new(FileReaderState {
        offset,
        length,
        file_changed,
        content_length: 0,
        bytes_remaining: 0,
        next: FileState::Idle,
        restart: false,
    })
}

impl FileReaderState {
    fn clear_file_lengths(&mut self) {
        self.content_length = 0;
        self.bytes_remaining = 0;
    }

    fn begin_file_init(&mut self, has_file: bool) -> bool {
        match self.next {
            // The new callback can reuse the pending open.
            FileState::OpenComplete => {
                debug_assert!(has_file);
                false
            }
            FileState::Idle => {
                debug_assert!(!self.restart);
                self.next = if has_file { FileState::Seek } else { FileState::Open };
                true
            }
            _ => {
                self.restart = true;
                false
            }
        }
    }

    fn file_content_length(&self, override_length: u64) -> u64 {
        if override_length != 0 {
            override_length
        } else {
            self.content_length
        }
    }

    fn file_bytes_remaining(&self) -> u64 {
        self.bytes_remaining
    }

    fn begin_file_read(&mut self, buffer_length: i32) -> i32 {
        debug_assert!(self.next == FileState::Idle);
        let count = self.bytes_remaining.min(buffer_length as u64) as i32;
        if count != 0 {
            self.next = FileState::ReadComplete;
        }
        count
    }

    fn advance_file(&mut self, mut result: i32) -> ffi::FileStep {
        use ffi::FileAction;
        use FileState::*;

        if self.restart {
            debug_assert!(self.next != OpenComplete);
            self.restart = false;
            self.next = Seek;
            result = 0;
        }

        let action = match std::mem::replace(&mut self.next, Idle) {
            Idle => FileAction::Done,
            Open => {
                self.next = OpenComplete;
                FileAction::Open
            }
            OpenComplete if result < 0 => FileAction::OpenFailed,
            OpenComplete => {
                result = 0;
                if self.offset != 0 {
                    self.next = SeekComplete;
                    FileAction::Seek
                } else {
                    self.next = InfoComplete;
                    FileAction::GetInfo
                }
            }
            Seek => {
                debug_assert_eq!(result, 0);
                self.next = SeekComplete;
                FileAction::Seek
            }
            SeekComplete if result < 0 => FileAction::SeekFailed,
            SeekComplete => {
                self.next = InfoComplete;
                FileAction::GetInfo
            }
            InfoComplete if result != 0 => FileAction::GetInfoFailed,
            InfoComplete => FileAction::ValidateInfo,
            ReadComplete => {
                if result == 0 {
                    result = self.file_changed;
                } else if result > 0 {
                    let bytes_read = result as u64;
                    debug_assert!(self.bytes_remaining >= bytes_read);
                    self.bytes_remaining = self.bytes_remaining.wrapping_sub(bytes_read);
                }
                FileAction::Done
            }
        };
        ffi::FileStep { action, result }
    }

    fn complete_file_info(
        &mut self,
        size: i64,
        modification_delta_us: i64,
        override_length: u64,
    ) -> i32 {
        // Timestamp conversions can lose precision, so allow a difference of
        // less than one second.
        if modification_delta_us >= 1_000_000 {
            return self.file_changed;
        }

        let size = size as u64;
        // Preserve the reported file size when the offset is at or beyond EOF.
        self.content_length =
            if self.offset < size { (size - self.offset).min(self.length) } else { size };
        self.bytes_remaining = self.file_content_length(override_length);
        0
    }
}

#[derive(Default)]
struct ElementsReaderState {
    index: usize,
    error: i32,
}

fn new_elements_reader_state() -> Box<ElementsReaderState> {
    Box::new(ElementsReaderState::default())
}

impl ElementsReaderState {
    fn reset_elements(&mut self) {
        *self = Self::default();
    }

    fn next_element_index(&self, count: usize) -> usize {
        if self.error == 0 && self.index < count {
            self.index
        } else {
            count
        }
    }

    fn select_element_read(&mut self, remaining: u64, available: i32) -> ffi::ElementAction {
        if remaining == 0 {
            self.index += 1;
            ffi::ElementAction::Skip
        } else if available == 0 {
            ffi::ElementAction::Done
        } else {
            ffi::ElementAction::Read
        }
    }

    fn complete_element_read(&mut self, result: i32) -> bool {
        debug_assert_eq!(self.error, 0);
        if result >= 0 {
            return true;
        }
        self.error = result;
        false
    }

    fn elements_read_result(&self, consumed: i32) -> i32 {
        if consumed > 0 {
            consumed
        } else {
            self.error
        }
    }
}

fn add_element_size(total: &mut ffi::UploadSize, length: u64) {
    if !total.valid {
        return;
    }
    match total.bytes.checked_add(length) {
        Some(bytes) => total.bytes = bytes,
        None => total.valid = false,
    }
}
