// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::shared_dictionary_transaction_policy")]
mod ffi {
    // These discriminants match the C++ encoding histogram enum.
    enum Encoding {
        NotUsed = 0,
        Brotli = 1,
        Zstd = 2,
    }

    enum ReadAction {
        Invalid,
        Defer,
        Decode,
        DictionaryLoadFailed,
    }

    extern "Rust" {
        type TransactionPolicy;
        fn new_transaction_policy(enable_zstd: bool) -> Box<TransactionPolicy>;
        fn advertise_encodings(
            self: &TransactionPolicy,
            existing: &[u8],
            has_existing: bool,
        ) -> Vec<u8>;
        fn response_encoding(self: &TransactionPolicy, content_encoding: &[u8]) -> Encoding;
        fn begin_dictionary_read(self: &mut TransactionPolicy) -> bool;
        fn finish_dictionary_read(self: &mut TransactionPolicy, succeeded: bool) -> bool;
        fn read_action(self: &mut TransactionPolicy) -> ReadAction;
    }
}

const BROTLI: &[u8] = b"dcb";
const ZSTD: &[u8] = b"dcz";
const SEPARATOR: &[u8] = b", ";

enum DictionaryRead {
    NotStarted,
    Reading { deferred: bool },
    Finished,
    Failed,
}

pub struct TransactionPolicy {
    enable_zstd: bool,
    dictionary_read: DictionaryRead,
}

fn new_transaction_policy(enable_zstd: bool) -> Box<TransactionPolicy> {
    Box::new(TransactionPolicy { enable_zstd, dictionary_read: DictionaryRead::NotStarted })
}

impl TransactionPolicy {
    fn advertise_encodings(&self, existing: &[u8], has_existing: bool) -> Vec<u8> {
        let mut value = Vec::new();
        if has_existing {
            value.extend_from_slice(existing);
            value.extend_from_slice(SEPARATOR);
        }
        value.extend_from_slice(BROTLI);
        if self.enable_zstd {
            value.extend_from_slice(SEPARATOR);
            value.extend_from_slice(ZSTD);
        }
        value
    }

    fn response_encoding(&self, content_encoding: &[u8]) -> ffi::Encoding {
        if content_encoding == BROTLI {
            ffi::Encoding::Brotli
        } else if self.enable_zstd && content_encoding == ZSTD {
            ffi::Encoding::Zstd
        } else {
            ffi::Encoding::NotUsed
        }
    }

    fn begin_dictionary_read(&mut self) -> bool {
        if matches!(self.dictionary_read, DictionaryRead::NotStarted) {
            self.dictionary_read = DictionaryRead::Reading { deferred: false };
            true
        } else {
            false
        }
    }

    // The caller resumes the native read after this state transition.
    fn finish_dictionary_read(&mut self, succeeded: bool) -> bool {
        let resume = matches!(self.dictionary_read, DictionaryRead::Reading { deferred: true });
        self.dictionary_read =
            if succeeded { DictionaryRead::Finished } else { DictionaryRead::Failed };
        resume
    }

    fn read_action(&mut self) -> ffi::ReadAction {
        match &mut self.dictionary_read {
            DictionaryRead::NotStarted => ffi::ReadAction::Invalid,
            DictionaryRead::Reading { deferred } => {
                *deferred = true;
                ffi::ReadAction::Defer
            }
            DictionaryRead::Finished => ffi::ReadAction::Decode,
            DictionaryRead::Failed => ffi::ReadAction::DictionaryLoadFailed,
        }
    }
}
