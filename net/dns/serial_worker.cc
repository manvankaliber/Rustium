// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/serial_worker.h"

#include <memory>
#include <utility>

#include "base/check_op.h"
#include "base/functional/bind.h"
#include "base/functional/callback.h"
#include "base/location.h"
#include "base/notreached.h"
#include "base/task/thread_pool.h"
#include "base/timer/timer.h"
#include "net/base/backoff_entry.h"
#include "net/dns/dns_network_config.rs.h"

namespace net {

namespace {
// Default retry configuration. Only in effect if |max_number_of_retries| is
// greater than 0.
constexpr BackoffEntry::Policy kDefaultBackoffPolicy = {
    0,     // Number of initial errors to ignore without backoff.
    5000,  // Initial delay for backoff in ms: 5 seconds.
    2,     // Factor to multiply for exponential backoff.
    0,     // Fuzzing percentage.
    -1,    // No maximum delay.
    -1,    // Don't discard entry.
    false  // Don't use initial delay unless the last was an error.
};
}  // namespace

namespace {
std::unique_ptr<SerialWorker::WorkItem> DoWork(
    std::unique_ptr<SerialWorker::WorkItem> work_item) {
  DCHECK(work_item);
  work_item->DoWork();
  return work_item;
}
}  // namespace

void SerialWorker::WorkItem::FollowupWork(base::OnceClosure closure) {
  std::move(closure).Run();
}

SerialWorker::SerialWorker(int max_number_of_retries,
                           const net::BackoffEntry::Policy* backoff_policy)
    : state_(dns_config_publish::new_worker(max_number_of_retries)),
      backoff_entry_(backoff_policy ? backoff_policy : &kDefaultBackoffPolicy) {
}

SerialWorker::~SerialWorker() = default;

void SerialWorker::WorkNow() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  // Not a retry; reset failure count and cancel the pending retry (if any).
  backoff_entry_.Reset();
  retry_timer_.Stop();
  WorkNowInternal();
}

void SerialWorker::WorkNowInternal() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  if (state_->request() == dns_config_publish::WorkerAction::Start) {
    auto weak_this = weak_factory_.GetWeakPtr();
    auto item = CreateWorkItem();
    if (weak_this && !IsCancelled()) {
      PostWork(std::move(item));
    }
  }
}

void SerialWorker::Cancel() {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  state_->cancel();
}

bool SerialWorker::IsCancelled() const {
  return state_->cancelled();
}

void SerialWorker::OnDoWorkFinished(std::unique_ptr<WorkItem> work_item) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  using dns_config_publish::WorkerAction;
  const auto action = state_->worker_done(/*followup_done=*/false);
  if (action == WorkerAction::Followup) {
    WorkItem* item = work_item.get();
    item->FollowupWork(base::BindOnce(&SerialWorker::OnFollowupWorkFinished,
                                      weak_factory_.GetWeakPtr(),
                                      std::move(work_item)));
  } else if (action == WorkerAction::Rerun) {
    PostWork(std::move(work_item));
  }
}

void SerialWorker::OnFollowupWorkFinished(std::unique_ptr<WorkItem> work_item) {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  using dns_config_publish::WorkerAction;
  const auto action = state_->worker_done(/*followup_done=*/true);
  if (action == WorkerAction::Rerun) {
    PostWork(std::move(work_item));
    return;
  }
  if (action != WorkerAction::Finish) {
    return;
  }

  auto weak_this = weak_factory_.GetWeakPtr();
  const bool succeeded = OnWorkFinished(std::move(work_item));
  if (!weak_this) {
    return;
  }
  if (!state_->should_retry(succeeded, backoff_entry_.failure_count())) {
    backoff_entry_.Reset();
    return;
  }
  backoff_entry_.InformOfRequest(/*succeeded=*/false);
  retry_timer_.Start(FROM_HERE, backoff_entry_.GetTimeUntilRelease(), this,
                     &SerialWorker::WorkNowInternal);
}

void SerialWorker::PostWork(std::unique_ptr<WorkItem> work_item) {
  // Do not retain the worker if the thread pool cannot post the reply.
  base::ThreadPool::PostTaskAndReplyWithResult(
      FROM_HERE,
      {base::MayBlock(), base::TaskShutdownBehavior::CONTINUE_ON_SHUTDOWN},
      base::BindOnce(&DoWork, std::move(work_item)),
      base::BindOnce(&SerialWorker::OnDoWorkFinished, AsWeakPtr()));
}

const BackoffEntry& SerialWorker::GetBackoffEntryForTesting() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return backoff_entry_;
}

const base::OneShotTimer& SerialWorker::GetRetryTimerForTesting() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return retry_timer_;
}

int SerialWorker::GetFailureCount() const {
  DCHECK_CALLED_ON_VALID_SEQUENCE(sequence_checker_);
  return backoff_entry_.failure_count();
}

base::WeakPtr<SerialWorker> SerialWorker::AsWeakPtr() {
  return weak_factory_.GetWeakPtr();
}

}  // namespace net
