// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/http/http_cache_writers.h"

#include <algorithm>
#include <cstdint>
#include <utility>

#include "base/byte_size.h"
#include "base/feature_list.h"
#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "base/logging.h"
#include "base/notreached.h"
#include "base/numerics/safe_conversions.h"
#include "base/pickle.h"
#include "base/task/single_thread_task_runner.h"
#include "net/base/features.h"
#include "net/base/net_errors.h"
#include "net/disk_cache/disk_cache.h"
#include "net/http/cache_body_compressor.h"
#include "net/http/http_cache_transaction.h"
#include "net/http/http_cache_writers.rs.h"
#include "net/http/http_response_info.h"
#include "net/http/http_status_code.h"
#include "net/http/partial_data.h"
#include "net/shared_dictionary/shared_dictionary_constants.h"

namespace net {

namespace {

using http_cache_writers::Action;
using http_cache_writers::EffectKind;
using http_cache_writers::IoResult;
using http_cache_writers::StopAction;
using http_cache_writers::Truncation;

}  // namespace

HttpCache::Writers::TransactionInfo::TransactionInfo(PartialData* partial_data,
                                                     bool is_truncated,
                                                     HttpResponseInfo info)
    : partial(partial_data), truncated(is_truncated), response_info(info) {}

HttpCache::Writers::TransactionInfo::~TransactionInfo() = default;

HttpCache::Writers::TransactionInfo::TransactionInfo(const TransactionInfo&) =
    default;

HttpCache::Writers::Writers(HttpCache* cache,
                            scoped_refptr<HttpCache::ActiveEntry> entry)
    : state_(http_cache_writers::new_writers_state(PARALLEL_WRITING_NONE,
                                                   ERR_IO_PENDING,
                                                   ERR_CACHE_WRITE_FAILURE,
                                                   ERR_CACHE_RACE)),
      cache_(cache),
      entry_(std::move(entry)) {
  DCHECK(cache_);
  DCHECK(entry_);
}

HttpCache::Writers::~Writers() = default;

size_t HttpCache::Writers::WriterId(const Transaction* transaction) {
  return reinterpret_cast<size_t>(transaction);
}

int HttpCache::Writers::Read(scoped_refptr<IOBuffer> buf,
                             int buf_len,
                             CompletionOnceCallback callback,
                             Transaction* transaction) {
  DCHECK(buf);
  DCHECK_GT(buf_len, 0);
  DCHECK(callback);
  DCHECK(transaction);
  if (state_->begin_read(WriterId(transaction), buf_len)) {
    waiting_for_read_.try_emplace(
        transaction, WaitingForRead{std::move(buf), std::move(callback)});
    return ERR_IO_PENDING;
  }

  DCHECK(!callback_);
  read_buf_ = std::move(buf);
  DCHECK(network_transaction_);
  int result = network_transaction_
                   ? network_transaction_->Read(read_buf_.get(), buf_len,
                                                MakeIOCallback())
                   : ERR_FAILED;
  if (result == ERR_IO_PENDING) {
    callback_ = std::move(callback);
    return result;
  }
  result = DoLoop(result);
  if (result == ERR_IO_PENDING) {
    callback_ = std::move(callback);
  }
  return result;
}

bool HttpCache::Writers::StopCaching(bool keep_entry) {
  const auto action = state_->stop_caching(
      keep_entry, compressor_ && compressor_->total_input_bytes() > 0);
  if (action == StopAction::Reject) {
    return false;
  }
  if (action == StopAction::Doom) {
    should_keep_entry_ = false;
    auto weak_this = weak_factory_.GetWeakPtr();
    cache_->WritersDoomEntryRestartTransactions(entry_.get());
    if (!weak_this) {
      return true;
    }
  }
  compressor_.reset();
  state_->stop_compression();
  return true;
}

void HttpCache::Writers::AddTransaction(
    Transaction* transaction,
    ParallelWritingPattern initial_writing_pattern,
    RequestPriority priority,
    const TransactionInfo& info) {
  DCHECK(transaction);
  const auto* headers = info.response_info.headers.get();
  const bool valid_full_response =
      !info.partial && headers &&
      (headers->response_code() == HTTP_OK ||
       headers->response_code() == HTTP_NOT_MODIFIED);
  should_keep_entry_ = state_->add_writer(
      WriterId(transaction), initial_writing_pattern,
      initial_writing_pattern == PARALLEL_WRITING_JOIN, info.partial != nullptr,
      info.truncated, headers != nullptr, valid_full_response);
  response_info_truncation_ = info.response_info;
  all_writers_.emplace(transaction, info.partial);

  priority_ = std::max(priority, priority_);
  if (network_transaction_) {
    network_transaction_->SetPriority(priority_);
  }
}

void HttpCache::Writers::SetNetworkTransaction(
    Transaction* transaction,
    std::unique_ptr<HttpTransaction> network_transaction) {
  DCHECK(HasTransaction(transaction));
  DCHECK(network_transaction);
  DCHECK(!network_transaction_);
  network_transaction_ = std::move(network_transaction);
  network_transaction_->SetPriority(priority_);
}

void HttpCache::Writers::ResetNetworkTransaction() {
  DCHECK(IsExclusive());
  DCHECK_EQ(1u, all_writers_.size());
  DCHECK(all_writers_.begin()->second);
  network_transaction_.reset();
}

void HttpCache::Writers::RemoveTransaction(Transaction* transaction,
                                           bool success) {
  if (!EraseTransaction(transaction, OK)) {
    return;
  }
  if (!success && ShouldTruncate()) {
    WriteResponseInfo(/*truncated=*/true);
  }
  // This call destroys the writer.
  cache_->WritersDoneWritingToEntry(entry_, success, should_keep_entry_,
                                    TransactionSet());
}

bool HttpCache::Writers::EraseTransaction(Transaction* transaction,
                                          int result) {
  auto it = all_writers_.find(transaction);
  CHECK(it != all_writers_.end());
  transaction->WriterAboutToBeRemovedFromEntry(result);
  all_writers_.erase(it);

  const auto removal = state_->remove_writer(WriterId(transaction));
  if (removal.reset_network) {
    // The network transaction may still refer to the removed consumer's
    // request info if no read has started.
    network_transaction_.reset();
  } else {
    UpdatePriority();
  }
  waiting_for_read_.erase(transaction);
  return removal.empty;
}

void HttpCache::Writers::UpdatePriority() {
  RequestPriority highest = MINIMUM_PRIORITY;
  for (const auto& writer : all_writers_) {
    highest = std::max(highest, writer.first->priority());
  }
  if (priority_ != highest) {
    if (network_transaction_) {
      network_transaction_->SetPriority(highest);
    }
    priority_ = highest;
  }
}

void HttpCache::Writers::CloseConnectionOnDestruction() {
  if (network_transaction_) {
    network_transaction_->CloseConnectionOnDestruction();
  }
}

bool HttpCache::Writers::IsEmpty() const {
  return state_->count() == 0;
}

bool HttpCache::Writers::HasTransaction(const Transaction* transaction) const {
  return state_->has_writer(WriterId(transaction));
}

bool HttpCache::Writers::IsExclusive() const {
  return state_->exclusive();
}

bool HttpCache::Writers::CanAddWriters(ParallelWritingPattern* reason) {
  const auto join = state_->join_status();
  *reason = static_cast<ParallelWritingPattern>(join.pattern);
  return join.allowed;
}

bool HttpCache::Writers::CanJoin() const {
  return state_->can_join(compressor_ && compressor_->total_input_bytes() == 0);
}

int HttpCache::Writers::GetTransactionsCount() const {
  return base::checked_cast<int>(state_->count());
}

bool HttpCache::Writers::network_read_only() const {
  return state_->network_read_only();
}

bool HttpCache::Writers::compressing_for_cache() const {
  return state_->compressing();
}

LoadState HttpCache::Writers::GetLoadState() const {
  return network_transaction_ ? network_transaction_->GetLoadState()
                              : LOAD_STATE_IDLE;
}

bool HttpCache::Writers::ShouldTruncate() {
  switch (state_->can_check_truncation(should_keep_entry_)) {
    case Truncation::Discard:
      should_keep_entry_ = false;
      return false;
    case Truncation::Skip:
      return false;
    case Truncation::Inspect:
      break;
    default:
      NOTREACHED();
  }
  const auto& headers = *response_info_truncation_.headers;
  const auto length = headers.GetContentLength();
  const bool resumable = length && !length->is_zero() &&
                         !headers.HasHeaderValue("Accept-Ranges", "none") &&
                         headers.HasStrongValidators();
  const int current_size =
      resumable ? entry_->GetEntry()->GetDataSize(kResponseContentIndex) : 0;
  const auto decision = http_cache_writers::check_truncation(
      resumable ? length->InBytes() : 0, current_size,
      current_size && headers.HasHeader("Content-Encoding"));
  if (decision == Truncation::Discard) {
    should_keep_entry_ = false;
  }
  return decision == Truncation::Mark;
}

bool HttpCache::Writers::SetEncodedBodySize() {
  if (!network_transaction_) {
    return false;
  }
  const auto received = network_transaction_->GetReceivedBodyBytes();
  if (received.is_zero()) {
    return false;
  }
  response_info_truncation_.encoded_body_size = received;
  return true;
}

scoped_refptr<IOBuffer> HttpCache::Writers::PickleResponseInfo(bool truncated) {
  return base::MakeRefCounted<PickledIOBuffer>(
      response_info_truncation_.MakePickle(/*skip_transient_headers=*/true,
                                           /*response_truncated=*/truncated));
}

void HttpCache::Writers::WriteResponseInfo(bool truncated) {
  auto data = PickleResponseInfo(truncated);
  entry_->GetEntry()->WriteData(kResponseInfoIndex, 0, data.get(), data->size(),
                                base::DoNothing(), true);
}

CompletionOnceCallback HttpCache::Writers::MakeIOCallback() {
  return base::BindOnce(&HttpCache::Writers::OnIOComplete,
                        weak_factory_.GetWeakPtr());
}

int HttpCache::Writers::DoLoop(int result) {
  auto step = state_->advance(IoResult{.result = result});
  for (;;) {
    if (step.timed_writer && !last_disk_cache_access_start_time_.is_null()) {
      reinterpret_cast<Transaction*>(step.timed_writer)
          ->AddDiskCacheWriteTime(base::TimeTicks::Now() -
                                  last_disk_cache_access_start_time_);
      last_disk_cache_access_start_time_ = base::TimeTicks();
    }

    switch (step.action) {
      case Action::Pending:
        return step.result;
      case Action::ValidatePartialRead: {
        PartialData* partial =
            all_writers_.at(reinterpret_cast<Transaction*>(step.writer));
        step = state_->advance(
            IoResult{.result = partial->IsNetworkReadOK(step.result)
                                   ? step.result
                                   : ERR_CONTENT_LENGTH_MISMATCH});
        continue;
      }
      case Action::WritePartial: {
        PartialData* partial =
            all_writers_.at(reinterpret_cast<Transaction*>(step.writer));
        step = state_->advance(IoResult{
            .result = partial->CacheWrite(entry_->GetEntry(), read_buf_.get(),
                                          step.result, MakeIOCallback())});
        continue;
      }
      case Action::WriteBody:
        step = state_->advance(WriteBody(step.result, step.try_compression));
        continue;
      case Action::InspectEof: {
        DCHECK(network_transaction_);
        const int64_t received =
            step.use_wire_size
                ? network_transaction_->GetReceivedBodyBytes().InBytes()
                : entry_->GetEntry()->GetDataSize(kResponseContentIndex);
        const auto length = network_transaction_->GetResponseInfo()
                                ->headers->GetContentLength();
        step = state_->inspect_eof(
            length ? static_cast<int64_t>(length->InBytes()) : -1, received);
        continue;
      }
      case Action::Finalize:
        step = state_->advance(FinalizeCompression());
        continue;
      case Action::WriteMetadata:
        step = state_->advance(WriteCompressedMetadata());
        continue;
      case Action::Done:
        break;
    }
    break;
  }

  for (const auto& effect : step.effects) {
    switch (effect.kind) {
      case EffectKind::NotifyWaiter:
        NotifyWaiter(reinterpret_cast<Transaction*>(effect.writer),
                     effect.result);
        break;
      case EffectKind::EraseWriter:
        EraseTransaction(reinterpret_cast<Transaction*>(effect.writer),
                         effect.result);
        break;
      case EffectKind::LogWriteFailure:
        DLOG(ERROR) << "failed to write response data to cache";
        break;
      case EffectKind::LogFinalizeLimit:
        DVLOG(1) << "zstd finalization exceeded max rounds";
        break;
      case EffectKind::DiscardEntry:
        should_keep_entry_ = false;
        break;
      case EffectKind::TruncateEntry:
        if (ShouldTruncate()) {
          WriteResponseInfo(/*truncated=*/true);
        }
        break;
      case EffectKind::ResetCompressor:
        compressor_.reset();
        break;
      case EffectKind::ReleaseMetadata:
        metadata_buf_.reset();
        break;
      case EffectKind::StoreEncodedSize:
        if (entry_ && response_info_truncation_.did_use_shared_dictionary &&
            SetEncodedBodySize()) {
          WriteResponseInfo(/*truncated=*/false);
        }
        break;
      case EffectKind::DoomEntry: {
        auto weak_this = weak_factory_.GetWeakPtr();
        cache_->WritersDoomEntryRestartTransactions(entry_.get());
        if (!weak_this) {
          return step.result;
        }
        break;
      }
      case EffectKind::FailEntry:
        SetCacheCallback(false, TransactionSet());
        break;
      case EffectKind::PromoteReaders:
        PromoteReaders();
        break;
    }
  }

  // The cache callback can delete this writer. Hold the consumer callback
  // locally and release the network read buffer before notifying the cache.
  CompletionOnceCallback callback = std::move(callback_);
  read_buf_.reset();
  DCHECK(!IsEmpty() || cache_callback_);
  if (cache_callback_) {
    std::move(cache_callback_).Run();
  }
  if (callback) {
    std::move(callback).Run(step.result);
  }
  return step.result;
}

void HttpCache::Writers::OnIOComplete(int result) {
  DoLoop(result);
}

void HttpCache::Writers::NotifyWaiter(Transaction* transaction, int result) {
  auto it = waiting_for_read_.find(transaction);
  CHECK(it != waiting_for_read_.end());
  if (result > 0) {
    it->second.buffer->span().copy_prefix_from(read_buf_->first(result));
  }
  base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE, base::BindOnce(std::move(it->second.callback), result));
  waiting_for_read_.erase(it);
}

void HttpCache::Writers::PromoteReaders() {
  DCHECK(waiting_for_read_.empty());
  TransactionSet readers;
  for (const auto& writer : all_writers_) {
    readers.insert(writer.first);
  }
  all_writers_.clear();
  state_->clear_writers_for_promotion();
  SetCacheCallback(true, std::move(readers));
}

void HttpCache::Writers::SetCacheCallback(bool success,
                                          TransactionSet make_readers) {
  DCHECK(!cache_callback_);
  cache_callback_ = base::BindOnce(&HttpCache::WritersDoneWritingToEntry,
                                   cache_->GetWeakPtr(), entry_, success,
                                   should_keep_entry_, std::move(make_readers));
}

bool HttpCache::Writers::ShouldCompressForCache() const {
#if defined(NET_DISABLE_ZSTD_COMPRESS)
  return false;
#else
  if (!base::FeatureList::IsEnabled(features::kHttpCacheZstdCompression) ||
      !base::FeatureList::IsEnabled(features::kHttpCacheZstdDecompression) ||
      !response_info_truncation_.did_use_shared_dictionary) {
    return false;
  }
  // The shared dictionary layer has already decoded dcb and dcz.
  const auto encoding = response_info_truncation_.headers->GetNormalizedHeader(
      "Content-Encoding");
  return !encoding ||
         *encoding == shared_dictionary::kSharedBrotliContentEncodingName ||
         *encoding == shared_dictionary::kSharedZstdContentEncodingName;
#endif
}

void HttpCache::Writers::InitCompression() {
  compressor_ = std::make_unique<CacheBodyCompressor>();
  if (!compressor_->Init()) {
    compressor_.reset();
    return;
  }
  if (const auto max_size = cache_->compression_max_size_for_testing()) {
    compressor_->set_max_uncompressed_size_for_testing(*max_size);  // IN-TEST
  }
}

IoResult HttpCache::Writers::WriteBody(int num_bytes, bool try_compression) {
  auto* disk_entry = entry_->GetEntry();
  const int offset = disk_entry->GetDataSize(kResponseContentIndex);
  last_disk_cache_access_start_time_ = base::TimeTicks::Now();
  if (offset == 0 && try_compression && ShouldCompressForCache()) {
    InitCompression();
  }
  if (!compressor_) {
    return {.result = disk_entry->WriteData(kResponseContentIndex, offset,
                                            read_buf_.get(), num_bytes,
                                            MakeIOCallback(), true)};
  }

  const int compressed = compressor_->Compress(read_buf_->first(num_bytes),
                                               /*is_last_chunk=*/false);
  int result = compressed;
  if (compressed > 0) {
    result = disk_entry->WriteData(kResponseContentIndex, offset,
                                   compressor_->output_buffer(), compressed,
                                   MakeIOCallback(), true);
  } else if (compressed < 0) {
    result = ERR_CACHE_WRITE_FAILURE;
  }
  return {.result = result,
          .compressing = true,
          .output_len = std::max(compressed, 0)};
}

IoResult HttpCache::Writers::FinalizeCompression() {
  CHECK(compressor_);
  const int remaining = compressor_->Finalize();
  if (remaining < 0) {
    return {.result = ERR_CACHE_WRITE_FAILURE};
  }
  const int length = base::checked_cast<int>(compressor_->output_length());
  int result = OK;
  if (length || remaining) {
    auto* disk_entry = entry_->GetEntry();
    result = disk_entry->WriteData(
        kResponseContentIndex, disk_entry->GetDataSize(kResponseContentIndex),
        compressor_->output_buffer(), length, MakeIOCallback(), true);
  }
  return {
      .result = result, .output_len = length, .finalize_remaining = remaining};
}

IoResult HttpCache::Writers::WriteCompressedMetadata() {
  CHECK(compressor_);
  response_info_truncation_.zstd_uncompressed_body_size =
      compressor_->total_input_bytes();
  SetEncodedBodySize();
  metadata_buf_ = PickleResponseInfo(/*truncated=*/false);
  compressor_.reset();
  const int length = metadata_buf_->size();
  return {.result = entry_->GetEntry()->WriteData(kResponseInfoIndex, 0,
                                                  metadata_buf_.get(), length,
                                                  MakeIOCallback(), true),
          .output_len = length};
}

}  // namespace net
