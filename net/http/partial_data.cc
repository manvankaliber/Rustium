// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/partial_data.h"

#include <optional>
#include <string_view>
#include <utility>
#include <vector>

#include "base/byte_size.h"
#include "base/check.h"
#include "base/check_op.h"
#include "base/functional/bind.h"
#include "base/logging.h"
#include "base/notreached.h"
#include "base/strings/string_number_conversions.h"
#include "base/strings/string_util.h"
#include "net/base/net_errors.h"
#include "net/disk_cache/disk_cache.h"
#include "net/http/http_byte_range.h"
#include "net/http/http_response_headers.h"
#include "net/http/http_status_code.h"
#include "net/http/http_util.h"
#include "net/http/partial_data_policy.rs.h"

namespace net {

namespace {

using partial_data_policy::CacheIoAction;
using partial_data_policy::ResponseAction;
using partial_data_policy::StoredSizeResult;
using partial_data_policy::StoredSizeSource;

constexpr char kLengthHeader[] = "Content-Length";
constexpr char kRangeHeader[] = "Content-Range";
constexpr int kDataStream = 1;

int64_t ContentLengthOrMissing(const HttpResponseHeaders& headers) {
  std::optional<base::ByteSize> length = headers.GetContentLength();
  // GetContentLength() parses a nonnegative int64_t.
  return length ? static_cast<int64_t>(length->InBytes()) : -1;
}

void SetRequestRange(HttpRequestHeaders& headers, const rust::String& range) {
  headers.SetHeader(HttpRequestHeaders::kRange,
                    std::string_view(range.data(), range.size()));
}

}  // namespace

PartialData::PartialData() : policy_(partial_data_policy::new_policy()) {}

PartialData::~PartialData() = default;

bool PartialData::Init(const HttpRequestHeaders& headers) {
  const auto range_header = headers.GetHeaderView(HttpRequestHeaders::kRange);
  std::vector<HttpByteRange> ranges;
  if (!range_header || !HttpUtil::ParseRangeHeader(*range_header, &ranges) ||
      ranges.size() != 1) {
    policy_->reject_request_range(range_header.has_value());
    return false;
  }

  const auto& range = ranges.front();
  if (!policy_->set_user_range(range.first_byte_position(),
                               range.last_byte_position(),
                               range.suffix_length())) {
    return false;
  }
  DVLOG(1) << "Range start: " << range.first_byte_position()
           << " end: " << range.last_byte_position();
  return true;
}

void PartialData::SetHeaders(const HttpRequestHeaders& headers) {
  DCHECK(extra_headers_.IsEmpty());
  extra_headers_ = headers;
}

void PartialData::RestoreHeaders(HttpRequestHeaders* headers) const {
  *headers = extra_headers_;
  const auto range = policy_->restored_range();
  if (!range.empty()) {
    SetRequestRange(*headers, range);
  }
}

int PartialData::ShouldValidateCache(disk_cache::Entry* entry,
                                     CompletionOnceCallback callback) {
  const auto plan = policy_->plan_validation();
  if (plan.length != 0) {
    DVLOG(3) << "ShouldValidateCache len: " << plan.length;
  }
  if (!plan.scan_sparse) {
    return plan.result;
  }

  DCHECK(callback_.is_null());
  disk_cache::RangeResult range = entry->GetAvailableRange(
      plan.offset, plan.length,
      base::BindOnce(&PartialData::GetAvailableRangeCompleted,
                     weak_factory_.GetWeakPtr()));
  const int result = policy_->record_available_range(
      range.start, range.available_len, range.net_error, ERR_IO_PENDING,
      /*completed=*/false);
  if (result == ERR_IO_PENDING) {
    callback_ = std::move(callback);
  }
  return result;
}

void PartialData::PrepareCacheValidation(disk_cache::Entry* entry,
                                         HttpRequestHeaders* headers) {
  const auto plan = policy_->prepare_validation();
  if (plan.use_extra_headers) {
    *headers = extra_headers_;
  }
  SetRequestRange(*headers, plan.range);
}

bool PartialData::IsCurrentRangeCached() const {
  return policy_->is_current_range_cached();
}

bool PartialData::IsLastRange() const {
  return policy_->is_last_range();
}

bool PartialData::UpdateFromStoredHeaders(const HttpResponseHeaders* headers,
                                          disk_cache::Entry* entry,
                                          bool truncated,
                                          bool writing_in_progress) {
  // Byte ranges from different responses cannot be combined for Vary: Range.
  size_t iter = 0;
  while (auto vary = headers->EnumerateHeader(&iter, "vary")) {
    if (base::EqualsCaseInsensitiveASCII(*vary, "range")) {
      return false;
    }
  }

  DCHECK(!truncated || headers->response_code() == HTTP_OK);
  const auto source = policy_->begin_stored_update(
      truncated, headers->response_code() == HTTP_PARTIAL_CONTENT,
      writing_in_progress);
  if (source == StoredSizeSource::Reject ||
      (source == StoredSizeSource::Truncated &&
       !headers->HasStrongValidators())) {
    return false;
  }

  const int64_t size = source == StoredSizeSource::CacheSize
                           ? entry->GetDataSize(kDataStream)
                           : ContentLengthOrMissing(*headers);
  const auto result = policy_->record_stored_size(source, size);
  switch (result) {
    case StoredSizeResult::Reject:
      return false;
    case StoredSizeResult::Resume:
      policy_->start_truncated_probe(size, entry->GetDataSize(kDataStream));
      return true;
    case StoredSizeResult::CheckSparse:
      DVLOG(2) << "UpdateFromStoredHeaders size: " << size;
      return headers->HasStrongValidators() && entry->CouldBeSparse();
    case StoredSizeResult::Complete:
      DVLOG(2) << "UpdateFromStoredHeaders size: " << size;
      return true;
  }
  NOTREACHED();
}

void PartialData::SetRangeToStartDownload() {
  policy_->restart_truncated_download();
}

bool PartialData::IsRequestedRangeOK() {
  return policy_->resolve_requested_range();
}

bool PartialData::ResponseHeadersOK(const HttpResponseHeaders* headers) {
  if (headers->response_code() == HTTP_NOT_MODIFIED) {
    return policy_->accepts_not_modified();
  }
  int64_t start, end, total_length;
  if (!headers->GetContentRangeFor206(&start, &end, &total_length)) {
    return false;
  }
  DCHECK_EQ(headers->response_code(), HTTP_PARTIAL_CONTENT);
  return policy_->accept_content_range(start, end, total_length,
                                       ContentLengthOrMissing(*headers));
}

void PartialData::FixResponseHeaders(HttpResponseHeaders* headers,
                                     bool success) {
  const auto plan = policy_->plan_response(success);
  switch (plan.action) {
    case ResponseAction::Keep:
      return;
    case ResponseAction::Reject:
      headers->ReplaceStatusLine(
          "HTTP/1.1 416 Requested Range Not Satisfiable");
      headers->SetHeader(kRangeHeader,
                         "bytes 0-0/" + base::NumberToString(plan.size));
      headers->SetHeader(kLengthHeader, "0");
      return;
    case ResponseAction::SetRange: {
      auto range = HttpByteRange::Bounded(plan.first, plan.last);
      range.set_suffix_length(plan.suffix);
      headers->UpdateWithNewRange(range, plan.size, plan.replace_range_status);
      return;
    }
    case ResponseAction::SetFullLength:
      if (headers->response_code() == HTTP_PARTIAL_CONTENT) {
        // TODO(rvargas): Is it safe to change the protocol version?
        headers->ReplaceStatusLine("HTTP/1.1 200 OK");
      }
      headers->RemoveHeader(kRangeHeader);
      headers->SetHeader(kLengthHeader, base::NumberToString(plan.size));
      return;
  }
  NOTREACHED();
}

void PartialData::FixContentLength(HttpResponseHeaders* headers) {
  headers->SetHeader(kLengthHeader,
                     base::NumberToString(policy_->resource_size()));
}

int PartialData::CacheRead(disk_cache::Entry* entry,
                           IOBuffer* data,
                           int data_len,
                           CompletionOnceCallback callback) {
  const auto plan = policy_->plan_cache_io(data_len, /*reading=*/true);
  switch (plan.action) {
    case CacheIoAction::Empty:
      return 0;
    case CacheIoAction::InvalidOffset:
      return ERR_INVALID_ARGUMENT;
    case CacheIoAction::Sparse:
      return entry->ReadSparseData(plan.offset, data, plan.length,
                                   std::move(callback));
    case CacheIoAction::Regular:
      return entry->ReadData(kDataStream, plan.offset, data, plan.length,
                             std::move(callback));
  }
  NOTREACHED();
}

bool PartialData::IsNetworkReadOK(int data_len) const {
  return policy_->is_network_read_ok(data_len);
}

int PartialData::CacheWrite(disk_cache::Entry* entry,
                            IOBuffer* data,
                            int data_len,
                            CompletionOnceCallback callback) {
  DVLOG(3) << "To write: " << data_len;
  const auto plan = policy_->plan_cache_io(data_len, /*reading=*/false);
  switch (plan.action) {
    case CacheIoAction::Empty:
      NOTREACHED();
    case CacheIoAction::InvalidOffset:
      return ERR_INVALID_ARGUMENT;
    case CacheIoAction::Sparse:
      return entry->WriteSparseData(plan.offset, data, plan.length,
                                    std::move(callback));
    case CacheIoAction::Regular:
      return entry->WriteData(kDataStream, plan.offset, data, plan.length,
                              std::move(callback), /*truncate=*/true);
  }
  NOTREACHED();
}

void PartialData::OnCacheReadCompleted(int result) {
  DVLOG(3) << "Read: " << result;
  policy_->complete_read(result, /*from_cache=*/true);
}

void PartialData::OnNetworkReadCompleted(int result) {
  policy_->complete_read(result, /*from_cache=*/false);
}

bool PartialData::initial_validation() const {
  return policy_->initial_validation();
}

bool PartialData::range_requested() const {
  return policy_->range_requested();
}

void PartialData::GetAvailableRangeCompleted(
    const disk_cache::RangeResult& result) {
  DCHECK(!callback_.is_null());
  DCHECK_NE(ERR_IO_PENDING, result.net_error);
  const int status = policy_->record_available_range(
      result.start, result.available_len, result.net_error, ERR_IO_PENDING,
      /*completed=*/true);
  std::move(callback_).Run(status);
}

}  // namespace net
