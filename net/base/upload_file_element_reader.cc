// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/base/upload_file_element_reader.h"

#include <memory>

#include "base/byte_size.h"
#include "base/check_op.h"
#include "base/functional/bind.h"
#include "base/location.h"
#include "base/logging.h"
#include "base/numerics/safe_conversions.h"
#include "base/task/task_runner.h"
#include "base/types/expected.h"
#include "net/base/file_stream.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/base/upload_readers.rs.h"

namespace net {

namespace {

// In tests, this value is used to override the return value of
// UploadFileElementReader::GetContentLength() when set to non-zero.
uint64_t overriding_content_length = 0;

}  // namespace

struct UploadFileElementReader::RustState {
  RustState(uint64_t range_offset, uint64_t range_length)
      : inner(upload_readers::new_file_reader_state(range_offset,
                                                    range_length,
                                                    ERR_UPLOAD_FILE_CHANGED)) {}

  rust::Box<upload_readers::FileReaderState> inner;
};

UploadFileElementReader::UploadFileElementReader(
    base::TaskRunner* task_runner,
    base::File file,
    const base::FilePath& path,
    uint64_t range_offset,
    uint64_t range_length,
    base::Time expected_modification_time)
    : task_runner_(task_runner),
      path_(path),
      range_offset_(range_offset),
      range_length_(range_length),
      expected_modification_time_(expected_modification_time),
      state_(std::make_unique<RustState>(range_offset, range_length)) {
  DCHECK(file.IsValid());
  DCHECK(task_runner_.get());
  file_stream_ = std::make_unique<FileStream>(std::move(file), task_runner);
}

UploadFileElementReader::UploadFileElementReader(
    base::TaskRunner* task_runner,
    const base::FilePath& path,
    uint64_t range_offset,
    uint64_t range_length,
    base::Time expected_modification_time)
    : task_runner_(task_runner),
      path_(path),
      range_offset_(range_offset),
      range_length_(range_length),
      expected_modification_time_(expected_modification_time),
      state_(std::make_unique<RustState>(range_offset, range_length)) {
  DCHECK(task_runner_.get());
}

UploadFileElementReader::~UploadFileElementReader() = default;

int UploadFileElementReader::Init(CompletionOnceCallback callback) {
  DCHECK(!callback.is_null());

  state_->inner->clear_file_lengths();
  pending_callback_.Reset();

  if (!state_->inner->begin_file_init(file_stream_ != nullptr)) {
    pending_callback_ = std::move(callback);
    return ERR_IO_PENDING;
  }

  int result = DoLoop(OK);
  if (result == ERR_IO_PENDING) {
    pending_callback_ = std::move(callback);
  }
  return result;
}

uint64_t UploadFileElementReader::GetContentLength() const {
  return state_->inner->file_content_length(overriding_content_length);
}

uint64_t UploadFileElementReader::BytesRemaining() const {
  return state_->inner->file_bytes_remaining();
}

int UploadFileElementReader::Read(IOBuffer* buf,
                                  int buf_length,
                                  CompletionOnceCallback callback) {
  DCHECK(!callback.is_null());
  DCHECK(file_stream_);

  int num_bytes_to_read = state_->inner->begin_file_read(buf_length);
  if (num_bytes_to_read == 0) {
    return 0;
  }

  auto read_result = file_stream_->Read(
      buf, num_bytes_to_read,
      base::BindOnce(
          [](base::WeakPtr<UploadFileElementReader> weak_this,
             base::expected<base::ByteSize, net::Error> result) {
            if (!weak_this) {
              return;
            }
            weak_this->OnIOComplete(
                result.has_value() ? base::checked_cast<int>(result->InBytes())
                                   : result.error());
          },
          weak_ptr_factory_.GetWeakPtr()));

  int result = read_result.has_value()
                   ? base::checked_cast<int>(read_result->InBytes())
                   : read_result.error();
  if (result != ERR_IO_PENDING) {
    result = DoLoop(result);
  }

  if (result == ERR_IO_PENDING) {
    pending_callback_ = std::move(callback);
  }

  return result;
}

int UploadFileElementReader::DoLoop(int result) {
  DCHECK_NE(result, ERR_IO_PENDING);

  using upload_readers::FileAction;

  while (result != ERR_IO_PENDING) {
    const auto step = state_->inner->advance_file(result);
    result = step.result;
    switch (step.action) {
      case FileAction::Done:
        return result;
      case FileAction::Open:
        result = DoOpen();
        break;
      case FileAction::Seek:
        result = DoSeek();
        break;
      case FileAction::GetInfo:
        result = DoGetFileInfo();
        break;
      case FileAction::ValidateInfo: {
        const int64_t modification_delta_us =
            expected_modification_time_.is_null()
                ? 0
                : (expected_modification_time_ - file_info_.last_modified)
                      .magnitude()
                      .InMicroseconds();
        return state_->inner->complete_file_info(
            file_info_.size, modification_delta_us, overriding_content_length);
      }
      case FileAction::OpenFailed:
        DLOG(WARNING) << "Failed to open \"" << path_.value()
                      << "\" for reading: " << result;
        file_stream_.reset();
        return result;
      case FileAction::SeekFailed:
        DLOG(WARNING) << "Failed to seek \"" << path_.value()
                      << "\" to offset: " << range_offset_ << " (" << result
                      << ")";
        return result;
      case FileAction::GetInfoFailed:
        DLOG(WARNING) << "Failed to get file info of \"" << path_.value()
                      << "\"";
        return result;
    }
  }

  return result;
}

int UploadFileElementReader::DoOpen() {
  DCHECK(!file_stream_);

  file_stream_ = std::make_unique<FileStream>(task_runner_.get());
  int result = file_stream_->Open(
      path_,
      base::File::FLAG_OPEN | base::File::FLAG_READ | base::File::FLAG_ASYNC,
      base::BindOnce(
          [](base::WeakPtr<UploadFileElementReader> weak_this,
             net::Error error) {
            if (weak_this) {
              weak_this->OnIOComplete(error);
            }
          },
          weak_ptr_factory_.GetWeakPtr()));
  DCHECK_GT(0, result);
  return result;
}

int UploadFileElementReader::DoSeek() {
  return file_stream_->Seek(
      range_offset_, base::BindOnce(
                         [](base::WeakPtr<UploadFileElementReader> weak_this,
                            base::expected<int64_t, net::Error> result) {
                           if (!weak_this) {
                             return;
                           }
                           weak_this->OnIOComplete(result.error_or(OK));
                         },
                         weak_ptr_factory_.GetWeakPtr()));
}

int UploadFileElementReader::DoGetFileInfo() {
  auto file_info = std::make_unique<base::File::Info>();
  auto* file_info_ptr = file_info.get();
  int result = file_stream_->GetFileInfo(
      file_info_ptr,
      base::BindOnce(
          [](base::WeakPtr<UploadFileElementReader> weak_this,
             std::unique_ptr<base::File::Info> file_info, net::Error error) {
            if (!weak_this) {
              return;
            }
            weak_this->file_info_ = *file_info;
            weak_this->OnIOComplete(error);
          },
          weak_ptr_factory_.GetWeakPtr(), std::move(file_info)));
  // GetFileInfo() can't succeed synchronously.
  DCHECK_NE(result, OK);
  return result;
}

void UploadFileElementReader::OnIOComplete(int result) {
  DCHECK(pending_callback_);

  result = DoLoop(result);

  if (result != ERR_IO_PENDING) {
    std::move(pending_callback_).Run(result);
  }
}

UploadFileElementReader::ScopedOverridingContentLengthForTests::
    ScopedOverridingContentLengthForTests(uint64_t value) {
  overriding_content_length = value;
}

UploadFileElementReader::ScopedOverridingContentLengthForTests::
    ~ScopedOverridingContentLengthForTests() {
  overriding_content_length = 0;
}

}  // namespace net
