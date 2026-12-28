// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <optional>
#include <vector>

#include "net/base/net_errors.h"
#include "net/socket/transport_client_socket_pool_scheduling_ffi.h"
#include "net/socket/transport_client_socket_pool_scheduling_original.h"
#include "net/socket/transport_pool.rs.h"
#include "testing/gtest/include/gtest/gtest.h"

namespace net {
namespace {

using transport_oracle::StalledGroup;

std::optional<size_t> RunRust(const std::vector<StalledGroup>& groups) {
  std::optional<size_t> best;
  int32_t priority = -1;
  uint64_t packed = 0;
  uint32_t count = 0;
  std::array<size_t, 16> indices;
  auto flush = [&]() {
    if (!count) {
      return;
    }
    int32_t selected = SelectStalledGroupBatch(packed, count, priority);
    EXPECT_GE(selected, -1);
    EXPECT_LT(selected, static_cast<int32_t>(count));
    if (selected >= 0 && selected < static_cast<int32_t>(count)) {
      best = indices[selected];
      priority = static_cast<int32_t>((packed >> (selected * 4)) & 0xf);
    }
    packed = 0;
    count = 0;
  };
  for (size_t i = 0; i < groups.size(); ++i) {
    if (!groups[i].eligible) {
      continue;
    }
    indices[count] = i;
    packed |= static_cast<uint64_t>(groups[i].top_priority) << (count * 4);
    if (++count == indices.size()) {
      flush();
    }
  }
  flush();
  return best;
}

TEST(TransportSchedulingPolicyTest, DifferentialOrderedGroups) {
  EXPECT_EQ(RunRust({}), transport_oracle::FindTopStalledGroup({}));
  for (size_t size = 0; size <= 40; ++size) {
    for (unsigned seed = 0; seed < 100; ++seed) {
      std::vector<StalledGroup> groups;
      for (size_t i = 0; i < size; ++i)
        groups.push_back({((i + seed) % 4) != 0,
                          static_cast<int>((i * 7 + seed / 3) % 6)});
      EXPECT_EQ(RunRust(groups), transport_oracle::FindTopStalledGroup(groups))
          << "size=" << size << " seed=" << seed;
    }
  }
}

TEST(TransportSchedulingPolicyTest, EqualPriorityKeepsEarlierBatch) {
  std::vector<StalledGroup> groups(33, {true, 5});
  EXPECT_EQ(RunRust(groups), std::optional<size_t>(0));
  groups[0].eligible = false;
  EXPECT_EQ(RunRust(groups), std::optional<size_t>(1));
}

using TimerAction = BackupTimerAction;

struct BackupTimerObservations {
  unsigned mask;
  std::vector<TimerAction> reads;

  bool Read(TimerAction check) {
    constexpr std::array kChecks = {
        TimerAction::kCheckJobsEmpty,     TimerAction::kCheckEstablished,
        TimerAction::kCheckPoolCapped,    TimerAction::kCheckGroupSlot,
        TimerAction::kCheckResolvingHost, TimerAction::kCheckRequestsEmpty,
    };
    const auto it = std::ranges::find(kChecks, check);
    EXPECT_NE(it, kChecks.end());
    reads.push_back(check);
    return (mask & (1u << (it - kChecks.begin()))) != 0;
  }

  bool JobsEmpty() { return Read(TimerAction::kCheckJobsEmpty); }
  bool HasEstablishedConnection() {
    return Read(TimerAction::kCheckEstablished);
  }
  bool PoolCapped() { return Read(TimerAction::kCheckPoolCapped); }
  bool HasAvailableSocketSlot() { return Read(TimerAction::kCheckGroupSlot); }
  bool IsResolvingHost() { return Read(TimerAction::kCheckResolvingHost); }
  bool RequestsEmpty() { return Read(TimerAction::kCheckRequestsEmpty); }
};

TEST(TransportSchedulingPolicyTest, DifferentialBackupTimerChecks) {
  using Result = transport_oracle::BackupTimerResult;
  constexpr std::array kExpectedActions = {
      TimerAction::kNoJobs,
      TimerAction::kStop,
      TimerAction::kCheckTimerRunning,
      TimerAction::kCreateJob,
  };
  for (unsigned mask = 0; mask < 64; ++mask) {
    SCOPED_TRACE(mask);
    BackupTimerObservations original{mask, {}};
    BackupTimerObservations rust{mask, {}};
    const Result expected = transport_oracle::OnBackupTimerFired(original);
    auto action = TimerAction::kCheckJobsEmpty;
    for (TimerAction check : original.reads) {
      ASSERT_EQ(action, check);
      action = BackupTimerStep(action, rust.Read(action));
    }
    EXPECT_EQ(action, kExpectedActions[static_cast<size_t>(expected)]);
  }
}

TEST(TransportSchedulingPolicyTest, BackupTimerArming) {
  EXPECT_EQ(BackupTimerStep(TimerAction::kCheckEnabled, false),
            TimerAction::kStop);
  EXPECT_EQ(BackupTimerStep(TimerAction::kCheckEnabled, true),
            TimerAction::kCheckGroupEmpty);
  EXPECT_EQ(BackupTimerStep(TimerAction::kCheckGroupEmpty, false),
            TimerAction::kStop);
  EXPECT_EQ(BackupTimerStep(TimerAction::kCheckGroupEmpty, true),
            TimerAction::kCheckTimerRunning);
  EXPECT_EQ(BackupTimerStep(TimerAction::kCheckTimerRunning, true),
            TimerAction::kStop);
  EXPECT_EQ(BackupTimerStep(TimerAction::kCheckTimerRunning, false),
            TimerAction::kArmTimer);
}

TEST(TransportSchedulingPolicyTest, DifferentialPreconnectRequestResults) {
  const std::vector<int> cases[] = {
      {},
      {OK},
      {ERR_PRECONNECT_MAX_SOCKET_LIMIT, ERR_IO_PENDING},
      {ERR_IO_PENDING, ERR_CONNECTION_FAILED, OK},
      {ERR_IO_PENDING, OK},
      {ERR_IO_PENDING, ERR_IO_PENDING, ERR_IO_PENDING},
  };
  for (const auto& results : cases) {
    const size_t num_sockets = 3;
    const auto expected =
        transport_oracle::RequestSockets(num_sockets, results);
    int last_result = OK;
    size_t pending = 0;
    size_t attempted = 0;
    for (int result : results) {
      last_result = result;
      ++attempted;
      const auto action = ClassifyPreconnectAttempt(result);
      if (action == PreconnectAttemptAction::kStop) {
        break;
      }
      if (action == PreconnectAttemptAction::kCountPending) {
        ++pending;
      }
    }
    const auto outcome =
        FinishPreconnectRequest(last_result, num_sockets, pending);
    EXPECT_EQ(attempted, expected.attempted);
    EXPECT_EQ(outcome.log_result, expected.log_result);
    EXPECT_EQ(outcome.return_result, expected.return_result);
    EXPECT_EQ(outcome.barrier_fill_count, expected.barrier_fill_count);
  }
}

TEST(TransportSchedulingPolicyTest, BatchAgainstFrozenRequestLoop) {
  // Every three-attempt sequence. The group may start partially occupied.
  constexpr int kResults[] = {OK, ERR_IO_PENDING, ERR_CONNECTION_FAILED,
                              ERR_PRECONNECT_MAX_SOCKET_LIMIT, 1};
  for (int first : kResults) {
    for (int second : kResults) {
      for (int third : kResults) {
        for (size_t occupied = 0; occupied <= 3; ++occupied) {
          std::vector<int> results{first, second, third};
          results.resize(3 - occupied);
          const auto expected = transport_oracle::RequestSockets(3, results);
          auto batch = transport_pool::start_batch(5, 3);
          for (int result : results) {
            ASSERT_TRUE(batch.needs_attempt(occupied + batch.attempts));
            if (!batch.record(result)) {
              break;
            }
          }
          const auto actual = batch.finish();
          EXPECT_EQ(batch.attempts, expected.attempted);
          EXPECT_EQ(actual.log_result, expected.log_result);
          EXPECT_EQ(actual.return_result, expected.return_result);
          EXPECT_EQ(actual.barrier_fill_count, expected.barrier_fill_count);
        }
      }
    }
  }
}

using CompletionAction = PreconnectCompletionAction;

struct PreconnectObservations {
  bool group_exists;
  int idle_socket_count;
  int init_result;
  bool reset = false;
  std::vector<CompletionAction> reads;

  bool HasActiveSocket() {
    reads.push_back(CompletionAction::kCheckActiveSocket);
    return group_exists;
  }
  int IdleSocketCount() {
    reads.push_back(CompletionAction::kCheckIdleSockets);
    return idle_socket_count;
  }
  int InitHandle() {
    reads.push_back(CompletionAction::kInitHandle);
    return init_result;
  }
  void ResetHandle() { reset = true; }
};

TEST(TransportSchedulingPolicyTest, DifferentialPreconnectCompletion) {
  const std::vector<int> cases[] = {
      {ERR_CONNECTION_FAILED, ERR_FAILED},
      {OK, ERR_CONNECTION_FAILED},
      {OK},
  };
  EXPECT_EQ(
      PreconnectCompletionStep(CompletionAction::kCheckPropagationEnabled, 0),
      CompletionAction::kSucceed);
  EXPECT_EQ(CombinePreconnectResults(ERR_CONNECTION_FAILED, ERR_FAILED),
            ERR_FAILED);
  for (const auto& results : cases) {
    for (bool group_exists : {false, true}) {
      for (int idle_socket_count : {0, 1}) {
        for (int init_result : {OK, ERR_IO_PENDING, ERR_CONNECTION_FAILED}) {
          PreconnectObservations original{
              group_exists, idle_socket_count, init_result, false, {}};
          const bool success =
              transport_oracle::OnPreconnectComplete(true, results, original);
          using transport_pool::Propagation;
          auto decision = transport_pool::propagate_results(
              true, rust::Slice<const int32_t>(results));
          if (decision == Propagation::CheckGroup) {
            decision = transport_pool::inspect_group(
                group_exists ? idle_socket_count : 0);
          }
          if (decision == Propagation::Acquire) {
            decision = transport_pool::acquired(init_result);
          }
          EXPECT_EQ(decision,
                    success ? Propagation::Succeed : Propagation::Fail);
          auto action = PreconnectCompletionStep(
              CompletionAction::kCheckPropagationEnabled, true);
          ASSERT_EQ(action, CompletionAction::kCombineResults);
          int combined = results.front();
          for (size_t i = 1; i < results.size(); ++i) {
            combined = CombinePreconnectResults(combined, results[i]);
          }
          action = PreconnectCompletionStep(action, combined);
          for (CompletionAction check : original.reads) {
            ASSERT_EQ(action, check);
            int observation = init_result;
            if (check == CompletionAction::kCheckActiveSocket) {
              observation = group_exists;
            } else if (check == CompletionAction::kCheckIdleSockets) {
              observation = idle_socket_count > 0;
            }
            action = PreconnectCompletionStep(action, observation);
          }
          EXPECT_EQ(action, success ? CompletionAction::kSucceed
                                    : CompletionAction::kFail);
          if (!original.reads.empty() &&
              original.reads.back() == CompletionAction::kInitHandle) {
            EXPECT_EQ(action == CompletionAction::kFail, original.reset);
          }
        }
      }
    }
  }
}

}  // namespace
}  // namespace net
