// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/base/elements_upload_data_stream.h"

#include <utility>

#include "base/check_op.h"
#include "base/functional/bind.h"
#include "base/logging.h"
#include "net/base/io_buffer.h"
#include "net/base/net_errors.h"
#include "net/base/upload_element_reader.h"
#include "net/base/upload_readers.rs.h"

namespace net {

struct ElementsUploadDataStream::RustState {
  rust::Box<upload_readers::ElementsReaderState> inner =
      upload_readers::new_elements_reader_state();
};

ElementsUploadDataStream::ElementsUploadDataStream(
    std::vector<std::unique_ptr<UploadElementReader>> element_readers,
    int64_t identifier)
    : UploadDataStream(false, identifier),
      element_readers_(std::move(element_readers)),
      state_(std::make_unique<RustState>()) {}

ElementsUploadDataStream::~ElementsUploadDataStream() = default;

std::unique_ptr<UploadDataStream> ElementsUploadDataStream::CreateWithReader(
    std::unique_ptr<UploadElementReader> reader) {
  std::vector<std::unique_ptr<UploadElementReader>> readers;
  readers.push_back(std::move(reader));
  return std::make_unique<ElementsUploadDataStream>(std::move(readers),
                                                    /*identifier=*/0);
}

int ElementsUploadDataStream::InitInternal(const NetLogWithSource& net_log) {
  return InitElements(0);
}

int ElementsUploadDataStream::ReadInternal(IOBuffer* buf, int buf_len) {
  DCHECK_GT(buf_len, 0);
  return ReadElements(base::MakeRefCounted<DrainableIOBuffer>(buf, buf_len));
}

bool ElementsUploadDataStream::IsInMemory() const {
  for (const std::unique_ptr<UploadElementReader>& it : element_readers_) {
    if (!it->IsInMemory()) {
      return false;
    }
  }
  return true;
}

const std::vector<std::unique_ptr<UploadElementReader>>*
ElementsUploadDataStream::GetElementReaders() const {
  return &element_readers_;
}

void ElementsUploadDataStream::ResetInternal() {
  weak_ptr_factory_.InvalidateWeakPtrs();
  state_->inner->reset_elements();
}

int ElementsUploadDataStream::InitElements(size_t start_index) {
  // Call Init() for all elements.
  for (size_t i = start_index; i < element_readers_.size(); ++i) {
    UploadElementReader* reader = element_readers_[i].get();
    // When new_result is ERR_IO_PENDING, InitInternal() will be called
    // with start_index == i + 1 when reader->Init() finishes.
    int result = reader->Init(
        base::BindOnce(&ElementsUploadDataStream::OnInitElementCompleted,
                       weak_ptr_factory_.GetWeakPtr(), i));
    DCHECK(result != ERR_IO_PENDING || !reader->IsInMemory());
    DCHECK_LE(result, OK);
    if (result != OK) {
      return result;
    }
  }

  upload_readers::UploadSize total_size{0, true};
  for (const auto& reader : element_readers_) {
    upload_readers::add_element_size(total_size, reader->GetContentLength());
  }

  if (!total_size.valid) {
    return ERR_FILE_TOO_BIG;
  }

  SetSize(total_size.bytes);
  return OK;
}

void ElementsUploadDataStream::OnInitElementCompleted(size_t index,
                                                      int result) {
  DCHECK_NE(ERR_IO_PENDING, result);

  // Check the last result.
  if (result == OK) {
    result = InitElements(index + 1);
  }

  if (result != ERR_IO_PENDING) {
    OnInitCompleted(result);
  }
}

int ElementsUploadDataStream::ReadElements(
    const scoped_refptr<DrainableIOBuffer>& buf) {
  using upload_readers::ElementAction;

  const size_t count = element_readers_.size();
  for (;;) {
    const size_t index = state_->inner->next_element_index(count);
    if (index == count) {
      break;
    }

    UploadElementReader* reader = element_readers_[index].get();
    const uint64_t remaining = reader->BytesRemaining();
    const int available = buf->BytesRemaining();
    const auto action =
        state_->inner->select_element_read(remaining, available);
    if (action == ElementAction::Skip) {
      continue;
    }
    if (action == ElementAction::Done) {
      break;
    }

    int result = reader->Read(
        buf.get(), available,
        base::BindOnce(&ElementsUploadDataStream::OnReadElementCompleted,
                       weak_ptr_factory_.GetWeakPtr(), buf));
    if (result == ERR_IO_PENDING) {
      return ERR_IO_PENDING;
    }
    ProcessReadResult(buf, result);
  }

  return state_->inner->elements_read_result(buf->BytesConsumed());
}

void ElementsUploadDataStream::OnReadElementCompleted(
    const scoped_refptr<DrainableIOBuffer>& buf,
    int result) {
  ProcessReadResult(buf, result);

  result = ReadElements(buf);
  if (result != ERR_IO_PENDING) {
    if (result < ERR_IO_PENDING) {
      LOG(ERROR) << "OnReadElementCompleted failed with Error: " << result;
    }
    OnReadCompleted(result);
  }
}

void ElementsUploadDataStream::ProcessReadResult(
    const scoped_refptr<DrainableIOBuffer>& buf,
    int result) {
  DCHECK_NE(ERR_IO_PENDING, result);
  if (state_->inner->complete_element_read(result)) {
    buf->DidConsume(result);
  }
}

}  // namespace net
