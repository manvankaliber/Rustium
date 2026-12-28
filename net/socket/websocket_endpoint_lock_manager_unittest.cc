// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/websocket_endpoint_lock_manager.h"

#include <array>
#include <vector>

#include "base/check.h"
#include "base/functional/bind.h"
#include "base/run_loop.h"
#include "base/test/gtest_util.h"
#include "base/test/scoped_feature_list.h"
#include "base/test/test_future.h"
#include "base/time/time.h"
#include "net/base/features.h"
#include "net/base/ip_address.h"
#include "net/base/net_errors.h"
#include "net/base/network_anonymization_key.h"
#include "net/log/net_log_with_source.h"
#include "net/socket/next_proto.h"
#include "net/socket/socket_test_util.h"
#include "net/test/gtest_util.h"
#include "net/test/test_with_task_environment.h"
#include "net/traffic_annotation/network_traffic_annotation.h"
#include "testing/gmock/include/gmock/gmock.h"
#include "testing/gtest/include/gtest/gtest.h"

namespace net {

namespace {

using test::IsError;
using test::IsOk;
using EndpointLock = WebSocketEndpointLockManager::EndpointLock;

class FakeWaiter {
 public:
  FakeWaiter() = default;

  void WaitForLock() { run_loop_.Run(); }

  void GotEndpointLock() {
    CHECK(!called_);
    called_ = true;
    run_loop_.Quit();
  }

  bool called() const { return called_; }

  base::OnceClosure GetCallback() {
    return base::BindOnce(&FakeWaiter::GotEndpointLock, base::Unretained(this));
  }

 private:
  bool called_ = false;
  base::RunLoop run_loop_;
};

class WebSocketEndpointLockManagerTest : public TestWithTaskEnvironment {
 protected:
  WebSocketEndpointLockManagerTest() {
    websocket_endpoint_lock_manager_.SetUnlockDelayForTesting(
        base::TimeDelta());
  }

  ~WebSocketEndpointLockManagerTest() override {
    // Permit any pending asynchronous unlock operations to complete.
    RunUntilIdle();
    // If this check fails then subsequent tests may fail.
    CHECK(websocket_endpoint_lock_manager_.IsEmpty());
  }

  IPEndPoint DummyEndpoint() {
    return IPEndPoint(IPAddress::IPv4Localhost(), 80);
  }

  void UnlockDummyEndpoint(int times) {
    for (int i = 0; i < times; ++i) {
      websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak_);
      RunUntilIdle();
    }
  }

  static void RunUntilIdle() { base::RunLoop().RunUntilIdle(); }

  WebSocketEndpointLockManager websocket_endpoint_lock_manager_;
  NetworkAnonymizationKey nak_;
};

TEST_F(WebSocketEndpointLockManagerTest, LockEndpointReturnsOkOnce) {
  std::array<FakeWaiter, 2> waiters;
  EndpointLock endpoint_lock1(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock1.LockEndpoint(waiters[0].GetCallback()), IsOk());
  EndpointLock endpoint_lock2(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock2.LockEndpoint(waiters[1].GetCallback()),
              IsError(ERR_IO_PENDING));

  UnlockDummyEndpoint(2);
}

TEST_F(WebSocketEndpointLockManagerTest, GotEndpointLockNotCalledOnOk) {
  FakeWaiter waiter;
  EndpointLock endpoint_lock(&websocket_endpoint_lock_manager_, DummyEndpoint(),
                             nak_);
  EXPECT_THAT(endpoint_lock.LockEndpoint(waiter.GetCallback()), IsOk());
  RunUntilIdle();
  EXPECT_FALSE(waiter.called());

  UnlockDummyEndpoint(1);
}

TEST_F(WebSocketEndpointLockManagerTest, GotEndpointLockNotCalledImmediately) {
  std::array<FakeWaiter, 2> waiters;
  EndpointLock endpoint_lock1(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock1.LockEndpoint(waiters[0].GetCallback()), IsOk());
  EndpointLock endpoint_lock2(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock2.LockEndpoint(waiters[1].GetCallback()),
              IsError(ERR_IO_PENDING));
  RunUntilIdle();
  EXPECT_FALSE(waiters[1].called());

  UnlockDummyEndpoint(2);
}

TEST_F(WebSocketEndpointLockManagerTest, GotEndpointLockCalledWhenUnlocked) {
  std::array<FakeWaiter, 2> waiters;
  EndpointLock endpoint_lock1(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock1.LockEndpoint(waiters[0].GetCallback()), IsOk());
  EndpointLock endpoint_lock2(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock2.LockEndpoint(waiters[1].GetCallback()),
              IsError(ERR_IO_PENDING));
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak_);
  RunUntilIdle();
  EXPECT_TRUE(waiters[1].called());

  UnlockDummyEndpoint(1);
}

TEST_F(WebSocketEndpointLockManagerTest,
       EndpointUnlockedIfWaiterAlreadyDeleted) {
  FakeWaiter first_lock_holder;
  EndpointLock first_endpoint_lock(&websocket_endpoint_lock_manager_,
                                   DummyEndpoint(), nak_);
  EXPECT_THAT(first_endpoint_lock.LockEndpoint(first_lock_holder.GetCallback()),
              IsOk());

  {
    FakeWaiter short_lived_waiter;
    EndpointLock short_lived_endpoint_lock(&websocket_endpoint_lock_manager_,
                                           DummyEndpoint(), nak_);
    EXPECT_THAT(short_lived_endpoint_lock.LockEndpoint(
                    short_lived_waiter.GetCallback()),
                IsError(ERR_IO_PENDING));
  }

  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak_);
  RunUntilIdle();

  FakeWaiter second_lock_holder;
  EndpointLock second_endpoint_lock(&websocket_endpoint_lock_manager_,
                                    DummyEndpoint(), nak_);
  EXPECT_THAT(
      second_endpoint_lock.LockEndpoint(second_lock_holder.GetCallback()),
      IsOk());

  UnlockDummyEndpoint(1);
}

TEST_F(WebSocketEndpointLockManagerTest, DeletingEndpointLockPassesOwnership) {
  std::array<FakeWaiter, 2> waiters;
  auto endpoint_lock1 = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock1->LockEndpoint(waiters[0].GetCallback()), IsOk());
  EndpointLock endpoint_lock2(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock2.LockEndpoint(waiters[1].GetCallback()),
              IsError(ERR_IO_PENDING));

  endpoint_lock1.reset();
  waiters[1].WaitForLock();
  EXPECT_FALSE(websocket_endpoint_lock_manager_.IsEmpty());

  UnlockDummyEndpoint(1);
  EXPECT_TRUE(websocket_endpoint_lock_manager_.IsEmpty());
}

// UnlockEndpoint() should cause any EndpointLock holding the lock for this
// endpoint to be unregistered.
TEST_F(WebSocketEndpointLockManagerTest, EndpointLockForgottenOnUnlock) {
  FakeWaiter waiter;

  EndpointLock endpoint_lock(&websocket_endpoint_lock_manager_, DummyEndpoint(),
                             nak_);
  EXPECT_THAT(endpoint_lock.LockEndpoint(waiter.GetCallback()), IsOk());
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak_);
  RunUntilIdle();
  EXPECT_TRUE(websocket_endpoint_lock_manager_.IsEmpty());
}

// Unlocking an endpoint multiple times should not cause issues.
TEST_F(WebSocketEndpointLockManagerTest, MultipleUnlockEndpoint) {
  std::array<FakeWaiter, 2> waiters;
  auto endpoint_lock1 = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock1->LockEndpoint(waiters[0].GetCallback()), IsOk());

  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak_);
  // Try to unlock when an unlock task has been posted but not run.
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak_);
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak_);
  // Destroying the lock should also be safe.
  endpoint_lock1.reset();

  // Lock should be available.
  EndpointLock endpoint_lock2(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock2.LockEndpoint(waiters[1].GetCallback()),
              IsError(ERR_IO_PENDING));
  waiters[1].WaitForLock();
  UnlockDummyEndpoint(1);
}

// Check that streams are assigned in FIFO order. Use a mix of unlocking
// methods.
TEST_F(WebSocketEndpointLockManagerTest, Fifo) {
  std::array<FakeWaiter, 4> waiters;
  auto endpoint_lock1 = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock1->LockEndpoint(waiters[0].GetCallback()), IsOk());
  auto endpoint_lock2 = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock2->LockEndpoint(waiters[1].GetCallback()),
              IsError(ERR_IO_PENDING));
  auto endpoint_lock3 = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock3->LockEndpoint(waiters[2].GetCallback()),
              IsError(ERR_IO_PENDING));
  auto endpoint_lock4 = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock4->LockEndpoint(waiters[3].GetCallback()),
              IsError(ERR_IO_PENDING));

  endpoint_lock1.reset();
  waiters[1].WaitForLock();
  EXPECT_FALSE(websocket_endpoint_lock_manager_.IsEmpty());
  EXPECT_FALSE(waiters[2].called());
  EXPECT_FALSE(waiters[3].called());

  UnlockDummyEndpoint(1);
  waiters[2].WaitForLock();
  EXPECT_FALSE(websocket_endpoint_lock_manager_.IsEmpty());
  EXPECT_FALSE(waiters[3].called());

  endpoint_lock3.reset();
  waiters[3].WaitForLock();
  EXPECT_FALSE(websocket_endpoint_lock_manager_.IsEmpty());
  UnlockDummyEndpoint(1);
}

// A handed-out lock can destroy itself and another queued waiter from its
// callback. The next surviving waiter still receives the lock asynchronously.
TEST_F(WebSocketEndpointLockManagerTest, ReentrantHandoffSkipsCancelledWaiter) {
  std::vector<int> events;
  FakeWaiter holder_callback;
  auto holder = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak_);
  EXPECT_THAT(holder->LockEndpoint(holder_callback.GetCallback()), IsOk());
  auto first = std::make_unique<EndpointLock>(&websocket_endpoint_lock_manager_,
                                              DummyEndpoint(), nak_);
  auto cancelled = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak_);
  auto last = std::make_unique<EndpointLock>(&websocket_endpoint_lock_manager_,
                                             DummyEndpoint(), nak_);
  EXPECT_THAT(first->LockEndpoint(base::BindOnce([&] {
    events.push_back(1);
    cancelled.reset();
    first.reset();
  })),
              IsError(ERR_IO_PENDING));
  EXPECT_THAT(
      cancelled->LockEndpoint(base::BindOnce([&] { events.push_back(2); })),
      IsError(ERR_IO_PENDING));
  EXPECT_THAT(last->LockEndpoint(base::BindOnce([&] { events.push_back(3); })),
              IsError(ERR_IO_PENDING));
  holder.reset();
  EXPECT_TRUE(events.empty());
  RunUntilIdle();
  EXPECT_THAT(events, testing::ElementsAre(1, 3));
  last.reset();
  RunUntilIdle();
  EXPECT_TRUE(websocket_endpoint_lock_manager_.IsEmpty());
}

TEST_F(WebSocketEndpointLockManagerTest,
       DestroyManagerDuringDelayDetachesWaitersAndReleasedLocks) {
  auto manager = std::make_unique<WebSocketEndpointLockManager>();
  manager->SetUnlockDelayForTesting(base::TimeDelta());
  std::array<FakeWaiter, 4> callbacks;
  auto holder =
      std::make_unique<EndpointLock>(manager.get(), DummyEndpoint(), nak_);
  auto first =
      std::make_unique<EndpointLock>(manager.get(), DummyEndpoint(), nak_);
  auto second =
      std::make_unique<EndpointLock>(manager.get(), DummyEndpoint(), nak_);
  auto unused =
      std::make_unique<EndpointLock>(manager.get(), DummyEndpoint(), nak_);
  ASSERT_THAT(holder->LockEndpoint(callbacks[0].GetCallback()), IsOk());
  ASSERT_THAT(first->LockEndpoint(callbacks[1].GetCallback()),
              IsError(ERR_IO_PENDING));
  ASSERT_THAT(second->LockEndpoint(callbacks[2].GetCallback()),
              IsError(ERR_IO_PENDING));
  manager->UnlockEndpoint(DummyEndpoint(), nak_);
  // The pending task has not run, and the released holder and both waiters
  // all outlive the manager.
  manager.reset();
  EXPECT_THAT(unused->LockEndpoint(callbacks[3].GetCallback()),
              IsError(ERR_ABORTED));
  second.reset();
  holder.reset();
  first.reset();
  unused.reset();
  RunUntilIdle();
  for (const auto& callback : callbacks) {
    EXPECT_FALSE(callback.called());
  }
}

TEST_F(WebSocketEndpointLockManagerTest,
       HandoffCallbackCanDestroyManagerWithOtherWaiters) {
  auto manager = std::make_unique<WebSocketEndpointLockManager>();
  manager->SetUnlockDelayForTesting(base::TimeDelta());
  FakeWaiter holder_callback;
  FakeWaiter last_callback;
  auto holder =
      std::make_unique<EndpointLock>(manager.get(), DummyEndpoint(), nak_);
  auto first =
      std::make_unique<EndpointLock>(manager.get(), DummyEndpoint(), nak_);
  auto last =
      std::make_unique<EndpointLock>(manager.get(), DummyEndpoint(), nak_);
  ASSERT_THAT(holder->LockEndpoint(holder_callback.GetCallback()), IsOk());
  bool handed_out = false;
  ASSERT_THAT(first->LockEndpoint(base::BindOnce([&] {
    handed_out = true;
    first.reset();  // Releases the lock and schedules a delay.
    manager.reset();
  })),
              IsError(ERR_IO_PENDING));
  ASSERT_THAT(last->LockEndpoint(last_callback.GetCallback()),
              IsError(ERR_IO_PENDING));
  holder.reset();
  RunUntilIdle();
  EXPECT_TRUE(handed_out);
  EXPECT_FALSE(manager);
  EXPECT_FALSE(last_callback.called());
  last.reset();
  RunUntilIdle();
  EXPECT_FALSE(last_callback.called());
}

TEST_F(WebSocketEndpointLockManagerTest, ManagerStillDchecksOnHeldLock) {
  EXPECT_DCHECK_DEATH({
    auto manager = std::make_unique<WebSocketEndpointLockManager>();
    EndpointLock holder(manager.get(), DummyEndpoint(), nak_);
    FakeWaiter callback;
    CHECK_EQ(OK, holder.LockEndpoint(callback.GetCallback()));
    manager.reset();
  });
}

// UnlockEndpoint() should always be asynchronous.
TEST_F(WebSocketEndpointLockManagerTest, UnlockEndpointIsAsynchronous) {
  std::array<FakeWaiter, 2> waiters;
  EndpointLock endpoint_lock1(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock1.LockEndpoint(waiters[1].GetCallback()), IsOk());
  EndpointLock endpoint_lock2(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock2.LockEndpoint(waiters[1].GetCallback()),
              IsError(ERR_IO_PENDING));

  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak_);
  EXPECT_FALSE(waiters[1].called());
  waiters[1].WaitForLock();

  UnlockDummyEndpoint(1);
}

// UnlockEndpoint() should normally have a delay.
TEST_F(WebSocketEndpointLockManagerTest, UnlockEndpointIsDelayed) {
  using base::TimeTicks;

  // This 1ms delay is too short for very slow environments (usually those
  // running memory checkers). In those environments, the code takes >1ms to run
  // and no delay is needed. Rather than increase the delay and slow down the
  // test everywhere, the test doesn't explicitly verify that a delay has been
  // applied. Instead it just verifies that the whole thing took >=1ms. 1ms is
  // easily enough for normal compiles even on Android, so the fact that there
  // is a delay is still checked on every platform.
  const base::TimeDelta unlock_delay = base::Milliseconds(1);
  websocket_endpoint_lock_manager_.SetUnlockDelayForTesting(unlock_delay);
  std::array<FakeWaiter, 2> waiters;
  EndpointLock endpoint_lock1(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock1.LockEndpoint(waiters[1].GetCallback()), IsOk());
  EndpointLock endpoint_lock2(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak_);
  EXPECT_THAT(endpoint_lock2.LockEndpoint(waiters[1].GetCallback()),
              IsError(ERR_IO_PENDING));

  TimeTicks before_unlock = TimeTicks::Now();
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak_);
  waiters[1].WaitForLock();
  TimeTicks after_unlock = TimeTicks::Now();
  EXPECT_GE(after_unlock - before_unlock, unlock_delay);
  websocket_endpoint_lock_manager_.SetUnlockDelayForTesting(base::TimeDelta());
  UnlockDummyEndpoint(1);
}

TEST_F(WebSocketEndpointLockManagerTest, Partitioning) {
  std::array<FakeWaiter, 2> waiters;
  NetworkAnonymizationKey nak1 = NetworkAnonymizationKey::CreateTransient();
  NetworkAnonymizationKey nak2 = NetworkAnonymizationKey::CreateTransient();

  // Lock endpoint with nak1.
  EndpointLock endpoint_lock1(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak1);
  EXPECT_THAT(endpoint_lock1.LockEndpoint(waiters[0].GetCallback()), IsOk());

  // Lock same endpoint with nak2. It should succeed immediately because they
  // are partitioned.
  EndpointLock endpoint_lock2(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak2);
  EXPECT_THAT(endpoint_lock2.LockEndpoint(waiters[1].GetCallback()), IsOk());

  // Lock same endpoint with nak1 again. It should block because nak1 is already
  // locked.
  FakeWaiter waiter3;
  EndpointLock endpoint_lock3(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak1);
  EXPECT_THAT(endpoint_lock3.LockEndpoint(waiter3.GetCallback()),
              IsError(ERR_IO_PENDING));

  // Unlock nak1.
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak1);
  waiter3.WaitForLock();
  EXPECT_TRUE(waiter3.called());

  // Clean up.
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak1);
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak2);
}

// Cancellation during the unlock delay affects only its NAK partition.
// A later waiter in that partition still gets the endpoint, while a different
// partition remains held until separately released.
TEST_F(WebSocketEndpointLockManagerTest,
       CancelDuringDelayKeepsNakPartitionsIndependent) {
  base::test::ScopedFeatureList scoped_features;
  scoped_features.InitAndEnableFeature(
      features::kPartitionWebSocketEndpointLocksByNetworkAnonymizationKey);
  NetworkAnonymizationKey nak1 = NetworkAnonymizationKey::CreateTransient();
  NetworkAnonymizationKey nak2 = NetworkAnonymizationKey::CreateTransient();
  std::array<FakeWaiter, 4> callbacks;
  EndpointLock first(&websocket_endpoint_lock_manager_, DummyEndpoint(), nak1);
  EndpointLock other(&websocket_endpoint_lock_manager_, DummyEndpoint(), nak2);
  ASSERT_THAT(first.LockEndpoint(callbacks[0].GetCallback()), IsOk());
  ASSERT_THAT(other.LockEndpoint(callbacks[1].GetCallback()), IsOk());
  auto cancelled = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak1);
  ASSERT_THAT(cancelled->LockEndpoint(callbacks[2].GetCallback()),
              IsError(ERR_IO_PENDING));
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak1);
  cancelled.reset();
  EndpointLock next(&websocket_endpoint_lock_manager_, DummyEndpoint(), nak1);
  ASSERT_THAT(next.LockEndpoint(callbacks[3].GetCallback()),
              IsError(ERR_IO_PENDING));
  EXPECT_FALSE(callbacks[3].called());
  RunUntilIdle();
  EXPECT_FALSE(callbacks[2].called());
  EXPECT_TRUE(callbacks[3].called());
  EXPECT_FALSE(websocket_endpoint_lock_manager_.IsEmpty());
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak1);
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak2);
  RunUntilIdle();
  EXPECT_TRUE(websocket_endpoint_lock_manager_.IsEmpty());
}

// With partitioning disabled, different NAKs share the same delayed lock;
// cancelling one queued lock still leaves the next waiter in FIFO order.
TEST_F(WebSocketEndpointLockManagerTest,
       CancelDuringDelayWithPartitioningDisabled) {
  base::test::ScopedFeatureList scoped_features;
  scoped_features.InitAndDisableFeature(
      features::kPartitionWebSocketEndpointLocksByNetworkAnonymizationKey);
  NetworkAnonymizationKey nak1 = NetworkAnonymizationKey::CreateTransient();
  NetworkAnonymizationKey nak2 = NetworkAnonymizationKey::CreateTransient();
  std::array<FakeWaiter, 3> callbacks;
  EndpointLock first(&websocket_endpoint_lock_manager_, DummyEndpoint(), nak1);
  ASSERT_THAT(first.LockEndpoint(callbacks[0].GetCallback()), IsOk());
  auto cancelled = std::make_unique<EndpointLock>(
      &websocket_endpoint_lock_manager_, DummyEndpoint(), nak2);
  ASSERT_THAT(cancelled->LockEndpoint(callbacks[1].GetCallback()),
              IsError(ERR_IO_PENDING));
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak1);
  cancelled.reset();
  EndpointLock next(&websocket_endpoint_lock_manager_, DummyEndpoint(), nak2);
  ASSERT_THAT(next.LockEndpoint(callbacks[2].GetCallback()),
              IsError(ERR_IO_PENDING));
  RunUntilIdle();
  EXPECT_FALSE(callbacks[1].called());
  EXPECT_TRUE(callbacks[2].called());
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak2);
  RunUntilIdle();
  EXPECT_TRUE(websocket_endpoint_lock_manager_.IsEmpty());
}

TEST_F(WebSocketEndpointLockManagerTest, NoPartitioningWhenDisabled) {
  base::test::ScopedFeatureList scoped_feature_list;
  scoped_feature_list.InitAndDisableFeature(
      features::kPartitionWebSocketEndpointLocksByNetworkAnonymizationKey);

  std::array<FakeWaiter, 2> waiters;
  NetworkAnonymizationKey nak1 = NetworkAnonymizationKey::CreateTransient();
  NetworkAnonymizationKey nak2 = NetworkAnonymizationKey::CreateTransient();

  // Lock endpoint with nak1.
  EndpointLock endpoint_lock1(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak1);
  EXPECT_THAT(endpoint_lock1.LockEndpoint(waiters[0].GetCallback()), IsOk());

  // Lock same endpoint with nak2. It should block because partitioning is
  // disabled, so they both use the empty NAK and thus clash.
  EndpointLock endpoint_lock2(&websocket_endpoint_lock_manager_,
                              DummyEndpoint(), nak2);
  EXPECT_THAT(endpoint_lock2.LockEndpoint(waiters[1].GetCallback()),
              IsError(ERR_IO_PENDING));

  // Unlock first lock.
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak1);
  waiters[1].WaitForLock();
  EXPECT_TRUE(waiters[1].called());

  // Clean up.
  websocket_endpoint_lock_manager_.UnlockEndpoint(DummyEndpoint(), nak2);
}

}  // namespace

}  // namespace net
