// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/socket/transport_client_socket_pool.h"

#include <algorithm>
#include <array>
#include <string_view>
#include <utility>

#include "base/auto_reset.h"
#include "base/barrier_callback.h"
#include "base/check_op.h"
#include "base/compiler_specific.h"
#include "base/format_macros.h"
#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "base/location.h"
#include "base/memory/ptr_util.h"
#include "base/notreached.h"
#include "base/strings/string_util.h"
#include "base/task/bind_post_task.h"
#include "base/task/single_thread_task_runner.h"
#include "base/time/time.h"
#include "base/values.h"
#include "net/base/features.h"
#include "net/base/host_port_pair.h"
#include "net/base/net_errors.h"
#include "net/base/proxy_server.h"
#include "net/log/net_log.h"
#include "net/log/net_log_event_type.h"
#include "net/log/net_log_source.h"
#include "net/socket/connect_job_factory.h"
#include "net/socket/retained_queue_ffi.h"
#include "net/socket/transport_assignment_ffi.h"
#include "net/socket/transport_client_socket_pool_scheduling_ffi.h"
#include "net/traffic_annotation/network_traffic_annotation.h"
#include "url/gurl.h"

extern "C" {
size_t rust_transport_assignment_hole(size_t rank,
                                      size_t request_count,
                                      size_t assigned,
                                      size_t unassigned);
size_t rust_transport_assignment_release(size_t request_count,
                                         size_t assigned,
                                         size_t unassigned);
int32_t rust_transport_stalled_select(uint64_t packed, uint32_t count,
                                      int32_t previous);
int32_t rust_transport_backup_timer_step(int32_t check, bool observed);
int32_t rust_transport_preconnect_attempt(int32_t result);
net::PreconnectRequestOutcome rust_transport_preconnect_request_finish(
    int32_t last_result,
    size_t num_sockets,
    size_t pending_count);
int32_t rust_transport_preconnect_result_combine(int32_t accumulated,
                                                int32_t next);
int32_t rust_transport_preconnect_completion_step(int32_t action,
                                                 int32_t observed);
int32_t rust_transport_idle_usable_step(int32_t state, bool value);
int32_t rust_transport_idle_release_step(int32_t state, bool value);
bool rust_transport_idle_expired(int64_t elapsed, int64_t timeout);
int32_t rust_transport_idle_cleanup(bool force, bool expired, int32_t usability);
int32_t rust_transport_idle_select_candidate(int32_t previous, bool was_used);
}

namespace net {

static_assert(MINIMUM_PRIORITY == 0 && MAXIMUM_PRIORITY == 5);
static_assert(OK == 0 && ERR_IO_PENDING == -1);

size_t RetainedQueueReplyLayoutForTesting(uint32_t field) {
  return rust_request_queue_reply_layout(field);
}

size_t TransportAssignmentHole(size_t rank,
                               size_t request_count,
                               size_t assigned,
                               size_t unassigned) {
  return rust_transport_assignment_hole(rank, request_count, assigned,
                                        unassigned);
}

size_t TransportAssignmentRelease(size_t request_count,
                                  size_t assigned,
                                  size_t unassigned) {
  return rust_transport_assignment_release(request_count, assigned, unassigned);
}

int32_t SelectStalledGroupBatch(uint64_t packed,
                                uint32_t count,
                                int32_t previous) {
  return rust_transport_stalled_select(packed, count, previous);
}

BackupTimerAction BackupTimerStep(BackupTimerAction check, bool observed) {
  return static_cast<BackupTimerAction>(
      rust_transport_backup_timer_step(static_cast<int32_t>(check), observed));
}

PreconnectAttemptAction ClassifyPreconnectAttempt(int32_t result) {
  return static_cast<PreconnectAttemptAction>(
      rust_transport_preconnect_attempt(result));
}

PreconnectRequestOutcome FinishPreconnectRequest(int32_t last_result,
                                                size_t num_sockets,
                                                size_t pending_count) {
  return rust_transport_preconnect_request_finish(last_result, num_sockets,
                                                  pending_count);
}

int32_t CombinePreconnectResults(int32_t accumulated, int32_t next) {
  return rust_transport_preconnect_result_combine(accumulated, next);
}

PreconnectCompletionAction PreconnectCompletionStep(
    PreconnectCompletionAction action,
    int32_t observed) {
  return static_cast<PreconnectCompletionAction>(
      rust_transport_preconnect_completion_step(static_cast<int32_t>(action),
                                                observed));
}

int32_t TransportIdlePolicy::UsabilityStep(int32_t state, bool value) {
  return rust_transport_idle_usable_step(state, value);
}
int32_t TransportIdlePolicy::ReleaseStep(int32_t state, bool value) {
  return rust_transport_idle_release_step(state, value);
}
bool TransportIdlePolicy::IsExpired(int64_t elapsed, int64_t timeout) {
  return rust_transport_idle_expired(elapsed, timeout);
}
int32_t TransportIdlePolicy::Cleanup(bool force, bool expired,
                                     int32_t usability) {
  return rust_transport_idle_cleanup(force, expired, usability);
}
TransportIdlePolicy::Selection TransportIdlePolicy::SelectCandidate(
    Selection previous,
    bool was_used) {
  return static_cast<Selection>(
      rust_transport_idle_select_candidate(static_cast<int32_t>(previous),
                                           was_used));
}

namespace {

// These values are the Rust state-machine protocol. Socket calls are kept here
// so that each provider observation occurs only when Rust requests it.
constexpr int32_t kObserveUsed = 0;
constexpr int32_t kObserveIdle = 1;
constexpr int32_t kObserveUnusedConnected = 2;
constexpr int32_t kUsable = 3;
constexpr int32_t kObserveUsedConnected = 4;
constexpr int32_t kRemoteClosed = 5;
constexpr int32_t kUnexpectedData = 6;

int32_t ObserveIdleUsability(StreamSocket* socket) {
  int32_t state =
      TransportIdlePolicy::UsabilityStep(kObserveUsed, socket->WasEverUsed());
  for (;;) {
    switch (state) {
      case kObserveIdle:
        state = TransportIdlePolicy::UsabilityStep(
            state, socket->IsConnectedAndIdle());
        break;
      case kObserveUnusedConnected:
      case kObserveUsedConnected:
        state = TransportIdlePolicy::UsabilityStep(state, socket->IsConnected());
        break;
      case kUsable:
      case kRemoteClosed:
      case kUnexpectedData:
        return state;
      default:
        NOTREACHED();
    }
  }
}

base::DictValue NetLogCreateConnectJobParams(
    bool backup_job,
    const ClientSocketPool::GroupId* group_id) {
  return base::DictValue()
      .Set("backup_job", backup_job)
      .Set("group_id", group_id->ToString());
}

}  // namespace

const char TransportClientSocketPool::kCertDatabaseChanged[] =
    "Cert database changed";
const char TransportClientSocketPool::kCertVerifierChanged[] =
    "Cert verifier changed";
const char TransportClientSocketPool::kClosedConnectionReturnedToPool[] =
    "Connection was closed when it was returned to the pool";
const char TransportClientSocketPool::kDataReceivedUnexpectedly[] =
    "Data received unexpectedly";
const char TransportClientSocketPool::kIdleTimeLimitExpired[] =
    "Idle time limit expired";
const char TransportClientSocketPool::kNetworkChanged[] = "Network changed";
const char TransportClientSocketPool::kRemoteSideClosedConnection[] =
    "Remote side closed connection";
const char TransportClientSocketPool::kSocketGenerationOutOfDate[] =
    "Socket generation out of date";
const char TransportClientSocketPool::kSocketPoolDestroyed[] =
    "Socket pool destroyed";
const char TransportClientSocketPool::kSslConfigChanged[] =
    "SSL configuration changed";

TransportClientSocketPool::Request::Request(
    ClientSocketHandle* handle,
    CompletionOnceCallback callback,
    const ProxyAuthCallback& proxy_auth_callback,
    RequestPriority priority,
    const SocketTag& socket_tag,
    RespectLimits respect_limits,
    Flags flags,
    scoped_refptr<SocketParams> socket_params,
    const std::optional<NetworkTrafficAnnotationTag>& proxy_annotation_tag,
    const NetLogWithSource& net_log)
    : handle_(handle),
      callback_(std::move(callback)),
      proxy_auth_callback_(proxy_auth_callback),
      priority_(priority),
      respect_limits_(respect_limits),
      flags_(flags),
      socket_params_(std::move(socket_params)),
      proxy_annotation_tag_(proxy_annotation_tag),
      net_log_(net_log),
      socket_tag_(socket_tag) {
  if (respect_limits_ == ClientSocketPool::RespectLimits::DISABLED)
    DCHECK_EQ(priority_, MAXIMUM_PRIORITY);
}

TransportClientSocketPool::Request::~Request() = default;

void TransportClientSocketPool::Request::AssignJob(ConnectJob* job) {
  DCHECK(job);
  DCHECK(!job_);
  job_ = job;
  if (job_->priority() != priority_)
    job_->ChangePriority(priority_);
}

ConnectJob* TransportClientSocketPool::Request::ReleaseJob() {
  DCHECK(job_);
  ConnectJob* job = job_;
  job_ = nullptr;
  return job;
}

struct TransportClientSocketPool::IdleSocket {
  // An idle socket can't be used if it is disconnected or has been used
  // before and has received data unexpectedly (hence no longer idle).  The
  // unread data would be mistaken for the beginning of the next response if
  // we were to use the socket for a new request.
  //
  // Note that a socket that has never been used before (like a preconnected
  // socket) may be used even with unread data.  This may be, e.g., a SPDY
  // SETTINGS frame.
  //
  // If the socket is not usable, |net_log_reason_utf8| is set to a string
  // indicating why the socket is not usable.
  bool IsUsable(const char** net_log_reason_utf8) const;

  std::unique_ptr<StreamSocket> socket;
  base::TimeTicks start_time;
};

TransportClientSocketPool::TransportClientSocketPool(
    size_t socket_soft_cap,
    size_t max_sockets_per_group,
    base::TimeDelta unused_idle_socket_timeout,
    const ProxyChain& proxy_chain,
    bool is_for_websockets,
    const CommonConnectJobParams* common_connect_job_params,
    bool cleanup_on_ip_address_change)
    : TransportClientSocketPool(socket_soft_cap,
                                max_sockets_per_group,
                                unused_idle_socket_timeout,
                                ClientSocketPool::used_idle_socket_timeout(),
                                proxy_chain,
                                is_for_websockets,
                                common_connect_job_params,
                                cleanup_on_ip_address_change,
                                std::make_unique<ConnectJobFactory>(),
                                common_connect_job_params->ssl_client_context,
                                /*connect_backup_jobs_enabled=*/true) {}

TransportClientSocketPool::~TransportClientSocketPool() {
  // Clean up any idle sockets and pending connect jobs.  Assert that we have no
  // remaining active sockets or pending requests.  They should have all been
  // cleaned up prior to |this| being destroyed.
  FlushWithError(ERR_ABORTED, kSocketPoolDestroyed);
  DCHECK(group_map_.empty());
  DCHECK(pending_callback_map_.empty());
  DCHECK_EQ(0u, connecting_socket_count_);
  DCHECK_EQ(0u, handed_out_socket_count_);
  CHECK(higher_pools_.empty());

  if (ssl_client_context_)
    ssl_client_context_->RemoveObserver(this);

  if (cleanup_on_ip_address_change_)
    NetworkChangeNotifier::RemoveIPAddressObserver(this);
}

std::unique_ptr<TransportClientSocketPool>
TransportClientSocketPool::CreateForTesting(
    size_t socket_soft_cap,
    size_t max_sockets_per_group,
    base::TimeDelta unused_idle_socket_timeout,
    base::TimeDelta used_idle_socket_timeout,
    const ProxyChain& proxy_chain,
    bool is_for_websockets,
    const CommonConnectJobParams* common_connect_job_params,
    std::unique_ptr<ConnectJobFactory> connect_job_factory,
    SSLClientContext* ssl_client_context,
    bool connect_backup_jobs_enabled) {
  return base::WrapUnique<TransportClientSocketPool>(
      new TransportClientSocketPool(
          socket_soft_cap, max_sockets_per_group, unused_idle_socket_timeout,
          used_idle_socket_timeout, proxy_chain, is_for_websockets,
          common_connect_job_params,
          /*cleanup_on_ip_address_change=*/true, std::move(connect_job_factory),
          ssl_client_context, connect_backup_jobs_enabled));
}

size_t TransportClientSocketPool::NumNeverAssignedConnectJobsInGroupForTesting(
    const GroupId& group_id) const {
  return group_map_.find(group_id)->second.never_assigned_job_count();
}

TransportClientSocketPool::CallbackResultPair::CallbackResultPair()
    : result(OK) {}

TransportClientSocketPool::CallbackResultPair::CallbackResultPair(
    CompletionOnceCallback callback_in,
    int result_in)
    : callback(std::move(callback_in)), result(result_in) {}

TransportClientSocketPool::CallbackResultPair::CallbackResultPair(
    TransportClientSocketPool::CallbackResultPair&& other) = default;

TransportClientSocketPool::CallbackResultPair&
TransportClientSocketPool::CallbackResultPair::operator=(
    TransportClientSocketPool::CallbackResultPair&& other) = default;

TransportClientSocketPool::CallbackResultPair::~CallbackResultPair() = default;

bool TransportClientSocketPool::IsStalled() const {
  // We don't count idle sockets here as they can be purged, so cannot be the
  // reason this pool is stalled.
  if ((SocketsInUse() - idle_socket_count_) < SocketSoftCap()) {
    return false;
  }
  // Further, in order to be stalled `this` must be using at least
  // `SocketSoftCap()` sockets AND `this` must have a request that is actually
  // stalled on the global socket limit.  To find such a request, look for a
  // group that has more requests than jobs AND where the number of sockets is
  // less than `max_sockets_per_group_`.  (If the number of sockets is equal to
  // `max_sockets_per_group_`, then the request is stalled on the group limit,
  // which does not count.)
  for (const auto& it : group_map_) {
    if (it.second.CanUseAdditionalSocketSlot(max_sockets_per_group_)) {
      return true;
    }
  }
  return false;
}

void TransportClientSocketPool::AddHigherLayeredPool(
    HigherLayeredPool* higher_pool) {
  CHECK(higher_pool);
  CHECK(!higher_pools_.contains(higher_pool));
  higher_pools_.insert(higher_pool);
}

void TransportClientSocketPool::RemoveHigherLayeredPool(
    HigherLayeredPool* higher_pool) {
  CHECK(higher_pool);
  CHECK(higher_pools_.contains(higher_pool));
  higher_pools_.erase(higher_pool);
}

int TransportClientSocketPool::RequestSocket(
    const GroupId& group_id,
    scoped_refptr<SocketParams> params,
    const std::optional<NetworkTrafficAnnotationTag>& proxy_annotation_tag,
    RequestPriority priority,
    const SocketTag& socket_tag,
    RespectLimits respect_limits,
    ClientSocketHandle* handle,
    CompletionOnceCallback callback,
    const ProxyAuthCallback& proxy_auth_callback,
    const NetLogWithSource& net_log) {
  CHECK(callback);
  CHECK(handle);

  NetLogTcpClientSocketPoolRequestedSocket(net_log, group_id);

  std::unique_ptr<Request> request = std::make_unique<Request>(
      handle, std::move(callback), proxy_auth_callback, priority, socket_tag,
      respect_limits, NORMAL, std::move(params), proxy_annotation_tag, net_log);

  // Cleanup any timed-out idle sockets.
  CleanupIdleSockets(false, nullptr /* net_log_reason_utf8 */);

  request->net_log().BeginEvent(NetLogEventType::SOCKET_POOL);

  int rv = RequestSocketInternal(
      group_id, *request,
      /*preconnect_done_closure=*/OnConnectJobCompleteCallback());
  if (rv != ERR_IO_PENDING) {
    if (rv == OK) {
      request->handle()->socket()->ApplySocketTag(request->socket_tag());
    }
    request->net_log().EndEventWithNetErrorCode(NetLogEventType::SOCKET_POOL,
                                                rv);
    CHECK(!request->handle()->is_initialized());
    request.reset();
  } else {
    Group* group = GetOrCreateGroup(group_id);
    group->InsertUnboundRequest(std::move(request));
    // Have to do this asynchronously, as closing sockets in higher level pools
    // call back in to |this|, which will cause all sorts of fun and exciting
    // re-entrancy issues if the socket pool is doing something else at the
    // time.
    if (group->CanUseAdditionalSocketSlot(max_sockets_per_group_)) {
      base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
          FROM_HERE,
          base::BindOnce(
              &TransportClientSocketPool::TryToCloseSocketsInLayeredPools,
              weak_factory_.GetWeakPtr()));
    }
  }
  return rv;
}

int TransportClientSocketPool::RequestSockets(
    const GroupId& group_id,
    scoped_refptr<SocketParams> params,
    const std::optional<NetworkTrafficAnnotationTag>& proxy_annotation_tag,
    size_t num_sockets,
    PreconnectCompletionCallback callback,
    const NetLogWithSource& net_log) {
  // TODO(eroman): Split out the host and port parameters.
  net_log.AddEvent(NetLogEventType::TCP_CLIENT_SOCKET_POOL_REQUESTED_SOCKETS,
                   [&] { return NetLogGroupIdParams(group_id); });

  Request request(nullptr /* no handle */, CompletionOnceCallback(),
                  ProxyAuthCallback(), IDLE, SocketTag(),
                  RespectLimits::ENABLED, NO_IDLE_SOCKETS, params,
                  proxy_annotation_tag, net_log);

  // Cleanup any timed-out idle sockets.
  CleanupIdleSockets(false, nullptr /* net_log_reason_utf8 */);

  if (num_sockets > max_sockets_per_group_) {
    num_sockets = max_sockets_per_group_;
  }

  request.net_log().BeginEventWithIntParams(
      NetLogEventType::SOCKET_POOL_CONNECTING_N_SOCKETS, "num_sockets",
      num_sockets);

  Group* group = GetOrCreateGroup(group_id);

  // RequestSocketsInternal() may delete the group.
  bool deleted_group = false;

  int rv = OK;

  base::RepeatingCallback<void(int)> preconnect_done_closure =
      base::BarrierCallback<int>(
          num_sockets,
          // The `preconnect_done_closure` is called when the connect job
          // is complete and destructed. Generally, `TransportClientSocketPool`
          // outlives the `ConnectJob`. One exception for this is when
          // `TransportClientSocketPool` is destroyed and we are cancelling the
          // existing `ConnectJob`. In this case, `preconnect_done_closure` will
          // be post tasked after the last `ConnectJob` is destroyed, meaning
          // that the closure may be called after the
          // `TransportClientSocketPool` is destroyed. Therefore, we need to
          // pass the closure to the task runner asynchronously.
          base::BindPostTaskToCurrentDefault(base::BindOnce(
              &TransportClientSocketPool::OnPreconnectConnectJobComplete,
              weak_factory_.GetWeakPtr(), std::move(callback), group_id, params,
              proxy_annotation_tag, net_log)));
  size_t pending_connect_job_count = 0;
  for (int num_iterations_left = num_sockets;
       group->NumActiveSocketSlots() < num_sockets && num_iterations_left > 0;
       num_iterations_left--) {
    rv = RequestSocketInternal(group_id, request, preconnect_done_closure);
    const auto action = ClassifyPreconnectAttempt(rv);
    if (action == PreconnectAttemptAction::kCountPending) {
      ++pending_connect_job_count;
    }
    if (action == PreconnectAttemptAction::kStop) {
      // We're encountering a synchronous error.  Give up.
      if (!group_map_.contains(group_id))
        deleted_group = true;
      break;
    }
    if (!group_map_.contains(group_id)) {
      // Unexpected.  The group should only be getting deleted on synchronous
      // error.
      NOTREACHED();
    }
  }

  if (!deleted_group && group->IsEmpty())
    RemoveGroup(group_id);

  const auto outcome =
      FinishPreconnectRequest(rv, num_sockets, pending_connect_job_count);
  request.net_log().EndEventWithNetErrorCode(
      NetLogEventType::SOCKET_POOL_CONNECTING_N_SOCKETS, outcome.log_result);

  // TODO(crbug.com/40843081): Consider reporting synchronous errors to callers.
  for (size_t i = 0; i < outcome.barrier_fill_count; ++i) {
    preconnect_done_closure.Run(outcome.log_result);
  }

  return outcome.return_result;
}

int TransportClientSocketPool::RequestSocketInternal(
    const GroupId& group_id,
    const Request& request,
    OnConnectJobCompleteCallback preconnect_done_closure) {
#if DCHECK_IS_ON()
  DCHECK(!request_in_process_);
  base::AutoReset<bool> auto_reset(&request_in_process_, true);
#endif  // DCHECK_IS_ON()

  ClientSocketHandle* const handle = request.handle();
  const bool preconnecting = !handle;
  DCHECK_EQ(preconnecting, !!preconnect_done_closure);

  UpdateExpandabilityBeforeAllocation();

  Group* group = nullptr;
  auto group_it = group_map_.find(group_id);
  if (group_it != group_map_.end()) {
    group = &group_it->second;

    if (!(request.flags() & NO_IDLE_SOCKETS)) {
      // Try to reuse a socket.
      if (AssignIdleSocketToRequest(request, group))
        return OK;
    }

    // If there are more ConnectJobs than pending requests, don't need to do
    // anything.  Can just wait for the extra job to connect, and then assign it
    // to the request.
    if (!preconnecting && group->TryToUseNeverAssignedConnectJob())
      return ERR_IO_PENDING;

    // Can we make another active socket now?
    if (!group->HasAvailableSocketSlot(max_sockets_per_group_) &&
        request.respect_limits() == RespectLimits::ENABLED) {
      // TODO(willchan): Consider whether or not we need to close a socket in a
      // higher layered group. I don't think this makes sense since we would
      // just reuse that socket then if we needed one and wouldn't make it down
      // to this layer.
      request.net_log().AddEvent(
          NetLogEventType::SOCKET_POOL_STALLED_MAX_SOCKETS_PER_GROUP);
      return preconnecting ? ERR_PRECONNECT_MAX_SOCKET_LIMIT : ERR_IO_PENDING;
    }
  }

  if (Expandability() == SocketPoolExpandability::kCapped &&
      request.respect_limits() == RespectLimits::ENABLED) {
    // NOTE(mmenke):  Wonder if we really need different code for each case
    // here.  Only reason for them now seems to be preconnects.
    if (idle_socket_count_ == 0) {
      // Checking for a stalled higher layer group here could result in
      // reentrancy issues, so instead return an error for preconnects and
      // ERR_IO_PENDING if invoked from another callsite.
      //
      // If RequestSocket() sees ERR_IO_PENDING, it will check if it should
      // trigger an async task to try and close a socket in a higher layered
      // pool, and then posts a task to do so, to avoid reentrancy issues. All
      // other callers (other than RequestSockets(), which is only for
      // preconnects) are only made on already pending requests, which have
      // already made it through this check.
      //
      // This isn't a perfect system, since SpdySessions don't inform this class
      // when they become idle, to potentially be closed, but it does mean a
      // reload, at least, will check for any idle SPDY sessions it can close if
      // stalled.
      request.net_log().AddEvent(
          NetLogEventType::SOCKET_POOL_STALLED_MAX_SOCKETS);
      return preconnecting ? ERR_PRECONNECT_MAX_SOCKET_LIMIT : ERR_IO_PENDING;
    }

    // There's an idle socket in this pool. Either that's because there's
    // still one in this group, but we got here due to preconnecting
    // bypassing idle sockets, or because there's an idle socket in another
    // group. Close idle sockets until we have capacity (or there are none
    // left outside the current group).
    while (idle_socket_count_ > 0) {
      if (!CloseOneIdleSocketExceptInGroup(group)) {
        break;
      }
      // We want to know if a new allocation could succeed, if not we must
      // release more idle sockets and try again.
      UpdateExpandabilityBeforeAllocation();
      if (Expandability() == SocketPoolExpandability::kUncapped) {
        break;
      }
    }
    // If the pool is still capped by now, there's no free capacity to allocate.
    if (Expandability() == SocketPoolExpandability::kCapped) {
      return preconnecting ? ERR_PRECONNECT_MAX_SOCKET_LIMIT : ERR_IO_PENDING;
    }
  }

  // We couldn't find a socket to reuse, and there's space to allocate one,
  // so allocate and connect a new one.
  group = GetOrCreateGroup(group_id);
  std::unique_ptr<ConnectJob> connect_job(CreateConnectJob(
      group_id, request.socket_params(), request.proxy_annotation_tag(),
      request.priority(), request.socket_tag(), group));
  connect_job->net_log().AddEvent(
      NetLogEventType::SOCKET_POOL_CONNECT_JOB_CREATED, [&] {
        return NetLogCreateConnectJobParams(false /* backup_job */, &group_id);
      });

  int rv = connect_job->Connect();
  if (rv == ERR_IO_PENDING) {
    if (preconnect_done_closure) {
      DCHECK(preconnecting);
      connect_job->set_done_closure(std::move(preconnect_done_closure));
    }
    // If we didn't have any sockets in this group, set a timer for potentially
    // creating a new one.  If the SYN is lost, this backup socket may complete
    // before the slow socket, improving end user latency.
    using Action = BackupTimerAction;
    if (BackupTimerStep(Action::kCheckEnabled, connect_backup_jobs_enabled_) ==
            Action::kCheckGroupEmpty &&
        BackupTimerStep(Action::kCheckGroupEmpty, group->IsEmpty()) ==
            Action::kCheckTimerRunning) {
      group->StartBackupJobTimer(group_id);
    }
    group->AddJob(std::move(connect_job), preconnecting);
    connecting_socket_count_++;
    return rv;
  }

  LogBoundConnectJobToRequest(connect_job->net_log().source(), request);
  if (preconnecting) {
    if (rv == OK)
      AddIdleSocket(connect_job->PassSocket(), group);
  } else {
    DCHECK(handle);
    if (rv != OK)
      handle->SetAdditionalErrorState(connect_job.get());
    std::unique_ptr<StreamSocket> socket = connect_job->PassSocket();
    if (socket) {
      HandOutSocket(std::move(socket),
                    StreamSocketHandle::SocketReuseType::kUnused,
                    connect_job->connect_timing(),
                    connect_job->GetResolutionDetails(), handle,
                    /*time_idle=*/base::TimeDelta(), group, request.net_log());
    }
  }
  if (group->IsEmpty())
    RemoveGroup(group_id);

  return rv;
}

bool TransportClientSocketPool::AssignIdleSocketToRequest(
    const Request& request,
    Group* group) {
  std::list<IdleSocket>* idle_sockets = group->mutable_idle_sockets();
  auto idle_socket_it = idle_sockets->end();
  using Selection = TransportIdlePolicy::Selection;
  Selection selection = Selection::kOldestRemaining;

  // Iterate through the idle sockets forwards (oldest to newest)
  //   * Delete any disconnected ones.
  //   * If we find a used idle socket, assign to |idle_socket|.  At the end,
  //   the |idle_socket_it| will be set to the newest used idle socket.
  for (auto it = idle_sockets->begin(); it != idle_sockets->end();) {
    // Check whether socket is usable. Note that it's unlikely that the socket
    // is not usable because this function is always invoked after a
    // reusability check, but in theory socket can be closed asynchronously.
    const char* net_log_reason_utf8;
    if (!it->IsUsable(&net_log_reason_utf8)) {
      it->socket->NetLog().AddEventWithStringParams(
          NetLogEventType::SOCKET_POOL_CLOSING_SOCKET, "reason",
          net_log_reason_utf8);
      QueueDestroySocket(std::move(it->socket));
      DecrementIdleCount();
      it = idle_sockets->erase(it);
      continue;
    }

    selection = TransportIdlePolicy::SelectCandidate(
        selection, it->socket->WasEverUsed());
    if (selection == Selection::kUseCurrent) {
      idle_socket_it = it;
    }

    ++it;
  }

  // If we haven't found an idle socket, that means there are no used idle
  // sockets.  Pick the oldest (first) idle socket (FIFO).

  if (selection == Selection::kOldestRemaining) {
    // Resolve the oldest remaining item after all unusable sockets are removed.
    idle_socket_it = idle_sockets->begin();
  }

  if (idle_socket_it != idle_sockets->end()) {
    DecrementIdleCount();
    base::TimeDelta idle_time =
        base::TimeTicks::Now() - idle_socket_it->start_time;
    std::unique_ptr<StreamSocket> socket = std::move(idle_socket_it->socket);
    idle_sockets->erase(idle_socket_it);
    // TODO(davidben): If |idle_time| is under some low watermark, consider
    // treating as UNUSED rather than UNUSED_IDLE. This will avoid
    // HttpNetworkTransaction retrying on some errors.
    ClientSocketHandle::SocketReuseType reuse_type =
        socket->WasEverUsed()
            ? StreamSocketHandle::SocketReuseType::kReusedIdle
            : StreamSocketHandle::SocketReuseType::kUnusedIdle;

    // Passing std::nullopt for resolution details. This behavior is slightly
    // different from SPDY/QUIC, where reused streams will continue to report
    // the resolution_details of the underlying session. Since preserving
    // resolution details for reused sockets is not critical for HTTP/1.1,
    // we don't pass them here.
    HandOutSocket(std::move(socket), reuse_type,
                  LoadTimingInfo::ConnectTiming(),
                  /*resolution_details=*/std::nullopt, request.handle(),
                  idle_time, group, request.net_log());
    return true;
  }

  return false;
}

// static
void TransportClientSocketPool::LogBoundConnectJobToRequest(
    const NetLogSource& connect_job_source,
    const Request& request) {
  request.net_log().AddEventReferencingSource(
      NetLogEventType::SOCKET_POOL_BOUND_TO_CONNECT_JOB, connect_job_source);
}

void TransportClientSocketPool::SetPriority(const GroupId& group_id,
                                            ClientSocketHandle* handle,
                                            RequestPriority priority) {
  auto group_it = group_map_.find(group_id);
  if (group_it == group_map_.end()) {
    DCHECK(pending_callback_map_.contains(handle));
    // The Request has already completed and been destroyed; nothing to
    // reprioritize.
    return;
  }

  group_it->second.SetPriority(handle, priority);
}

void TransportClientSocketPool::CancelRequest(const GroupId& group_id,
                                              ClientSocketHandle* handle,
                                              bool cancel_connect_job) {
  auto callback_it = pending_callback_map_.find(handle);
  if (callback_it != pending_callback_map_.end()) {
    int result = callback_it->second.result;
    pending_callback_map_.erase(callback_it);
    std::unique_ptr<StreamSocket> socket = handle->PassSocket();
    if (socket) {
      if (result != OK) {
        socket->Disconnect();
      } else if (cancel_connect_job) {
        // Close the socket if |cancel_connect_job| is true and there are no
        // other pending requests.
        Group* group = GetOrCreateGroup(group_id);
        if (group->unbound_request_count() == 0)
          socket->Disconnect();
      }
      ReleaseSocket(handle->group_id(), std::move(socket),
                    handle->group_generation());
    }
    return;
  }

  CHECK(group_map_.contains(group_id));
  Group* group = GetOrCreateGroup(group_id);

  std::unique_ptr<Request> request = group->FindAndRemoveBoundRequest(handle);
  if (request) {
    --connecting_socket_count_;
    UpdateExpandabilityAfterRelease();
    OnAvailableSocketSlot(group_id, group);
    CheckForStalledSocketGroups();
    return;
  }

  // Search |unbound_requests_| for matching handle.
  request = group->FindAndRemoveUnboundRequest(handle);
  if (request) {
    request->net_log().AddEvent(NetLogEventType::CANCELLED);
    request->net_log().EndEvent(NetLogEventType::SOCKET_POOL);

    // Let the job run, unless |cancel_connect_job| is true, or we're at the
    // socket limit and there are no other requests waiting on the job.
    bool reached_limit = Expandability() == SocketPoolExpandability::kCapped;
    if (group->jobs().size() > group->unbound_request_count() &&
        (cancel_connect_job || reached_limit)) {
      RemoveConnectJob(group->jobs().begin()->get(), group);
      if (group->IsEmpty())
        RemoveGroup(group->group_id());
      UpdateExpandabilityAfterRelease();
      if (reached_limit)
        CheckForStalledSocketGroups();
    }
  }
}

void TransportClientSocketPool::CloseIdleSockets(
    const char* net_log_reason_utf8) {
  CleanupIdleSockets(true, net_log_reason_utf8);
  DestroyQueuedSockets();
  DCHECK_EQ(0u, idle_socket_count_);
}

void TransportClientSocketPool::CloseIdleSocketsInGroup(
    const GroupId& group_id,
    const char* net_log_reason_utf8) {
  if (idle_socket_count_ == 0)
    return;
  auto it = group_map_.find(group_id);
  if (it == group_map_.end())
    return;
  CleanupIdleSocketsInGroup(true, &it->second, base::TimeTicks::Now(),
                            net_log_reason_utf8);
  if (it->second.IsEmpty()) {
    RemoveGroup(it);
  }
}

size_t TransportClientSocketPool::IdleSocketCount() const {
  return idle_socket_count_;
}

size_t TransportClientSocketPool::IdleSocketCountInGroup(
    const GroupId& group_id) const {
  auto i = group_map_.find(group_id);
  CHECK(i != group_map_.end());

  return i->second.idle_sockets().size();
}

LoadState TransportClientSocketPool::GetLoadState(
    const GroupId& group_id,
    const ClientSocketHandle* handle) const {
  if (pending_callback_map_.contains(handle))
    return LOAD_STATE_CONNECTING;

  auto group_it = group_map_.find(group_id);
  if (group_it == group_map_.end()) {
    // TODO(mmenke):  This is actually reached in the wild, for unknown reasons.
    // Would be great to understand why, and if it's a bug, fix it.  If not,
    // should have a test for that case.
    NOTREACHED();
  }

  const Group& group = group_it->second;
  ConnectJob* job = group.GetConnectJobForHandle(handle);
  if (job)
    return job->GetLoadState();

  if (group.CanUseAdditionalSocketSlot(max_sockets_per_group_))
    return LOAD_STATE_WAITING_FOR_STALLED_SOCKET_POOL;
  return LOAD_STATE_WAITING_FOR_AVAILABLE_SOCKET;
}

base::Value TransportClientSocketPool::GetInfoAsValue(
    const std::string& name,
    const std::string& type) const {
  // TODO(mmenke): This currently doesn't return bound Requests or ConnectJobs.
  auto dict =
      base::DictValue()
          .Set("name", name)
          .Set("type", type)
          .Set("handed_out_socket_count",
               static_cast<int>(handed_out_socket_count_))
          .Set("connecting_socket_count",
               static_cast<int>(connecting_socket_count_))
          .Set("idle_socket_count", static_cast<int>(idle_socket_count_))
          .Set("socket_soft_cap", static_cast<int>(SocketSoftCap()))
          .Set("max_sockets_per_group",
               static_cast<int>(max_sockets_per_group_))
          .Set("additional_capacity", std::string(AdditionalCapacity()));

  if (group_map_.empty())
    return base::Value(std::move(dict));

  base::DictValue all_groups_dict;
  for (const auto& entry : group_map_) {
    const Group* group = &entry.second;

    base::ListValue idle_socket_list;
    for (const auto& idle_socket : group->idle_sockets()) {
      int source_id = idle_socket.socket->NetLog().source().id;
      idle_socket_list.Append(source_id);
    }

    base::ListValue connect_jobs_list;
    for (const auto& job : group->jobs()) {
      int source_id = job->net_log().source().id;
      connect_jobs_list.Append(source_id);
    }

    auto group_dict =
        base::DictValue()
            .Set("pending_request_count",
                 static_cast<int>(group->unbound_request_count()))
            .Set("active_socket_count",
                 static_cast<int>(group->active_socket_count()))
            .Set("idle_sockets", std::move(idle_socket_list))
            .Set("connect_jobs", std::move(connect_jobs_list))
            .Set("is_stalled",
                 group->CanUseAdditionalSocketSlot(max_sockets_per_group_))
            .Set("backup_job_timer_is_running",
                 group->BackupJobTimerIsRunning());

    if (group->has_unbound_requests()) {
      group_dict.Set("top_pending_priority",
                     RequestPriorityToString(group->TopPendingPriority()));
    }

    all_groups_dict.Set(entry.first.ToString(), std::move(group_dict));
  }
  dict.Set("groups", std::move(all_groups_dict));
  return base::Value(std::move(dict));
}

bool TransportClientSocketPool::HasActiveSocket(const GroupId& group_id) const {
  return HasGroup(group_id);
}

size_t TransportClientSocketPool::SocketsInUse() const {
  // Each connecting socket will eventually connect and be handed out.
  return handed_out_socket_count_ + connecting_socket_count_ +
         idle_socket_count_;
}

bool TransportClientSocketPool::IdleSocket::IsUsable(
    const char** net_log_reason_utf8) const {
  DCHECK(net_log_reason_utf8);
  switch (ObserveIdleUsability(socket.get())) {
    case kUsable:
      return true;
    case kRemoteClosed:
      *net_log_reason_utf8 = kRemoteSideClosedConnection;
      return false;
    case kUnexpectedData:
      *net_log_reason_utf8 = kDataReceivedUnexpectedly;
      return false;
    default:
      NOTREACHED();
  }
}

TransportClientSocketPool::TransportClientSocketPool(
    size_t socket_soft_cap,
    size_t max_sockets_per_group,
    base::TimeDelta unused_idle_socket_timeout,
    base::TimeDelta used_idle_socket_timeout,
    const ProxyChain& proxy_chain,
    bool is_for_websockets,
    const CommonConnectJobParams* common_connect_job_params,
    bool cleanup_on_ip_address_change,
    std::unique_ptr<ConnectJobFactory> connect_job_factory,
    SSLClientContext* ssl_client_context,
    bool connect_backup_jobs_enabled)
    : ClientSocketPool(socket_soft_cap,
                       proxy_chain,
                       is_for_websockets,
                       common_connect_job_params,
                       std::move(connect_job_factory)),
      max_sockets_per_group_(max_sockets_per_group),
      unused_idle_socket_timeout_(unused_idle_socket_timeout),
      used_idle_socket_timeout_(used_idle_socket_timeout),
      cleanup_on_ip_address_change_(cleanup_on_ip_address_change),
      connect_backup_jobs_enabled_(
          connect_backup_jobs_enabled &&
          base::FeatureList::IsEnabled(
              net::features::kPermitTcpSocketPoolConnectBackupJobs)),
      ssl_client_context_(ssl_client_context) {
  DCHECK_LE(max_sockets_per_group, socket_soft_cap);

  if (cleanup_on_ip_address_change_)
    NetworkChangeNotifier::AddIPAddressObserver(this);

  if (ssl_client_context_)
    ssl_client_context_->AddObserver(this);
}

void TransportClientSocketPool::OnSSLConfigChanged(
    SSLClientContext::SSLConfigChangeType change_type) {
  const char* message = nullptr;
  // When the SSL config or cert verifier config changes, flush all idle
  // sockets so they won't get reused, and allow any active sockets to finish,
  // but don't put them back in the socket pool.
  switch (change_type) {
    case SSLClientContext::SSLConfigChangeType::kSSLConfigChanged:
      message = kNetworkChanged;
      break;
    case SSLClientContext::SSLConfigChangeType::kCertDatabaseChanged:
      message = kCertDatabaseChanged;
      break;
    case SSLClientContext::SSLConfigChangeType::kCertVerifierChanged:
      message = kCertVerifierChanged;
      break;
  };

  base::TimeTicks now = base::TimeTicks::Now();
  for (auto it = group_map_.begin(); it != group_map_.end();) {
    it = RefreshGroup(it, now, message);
  }
  CheckForStalledSocketGroups();
}

// TODO(crbug.com/40181080): Get `server` as SchemeHostPort?
void TransportClientSocketPool::OnSSLConfigForServersChanged(
    const base::flat_set<HostPortPair>& servers) {
  // Current time value. Retrieving it once at the function start rather than
  // inside the inner loop, since it shouldn't change by any meaningful amount.
  //
  // TODO(davidben): This value is not actually needed because
  // CleanupIdleSocketsInGroup() is called with |force| = true. Tidy up
  // interfaces so the parameter is not necessary.
  base::TimeTicks now = base::TimeTicks::Now();

  // If the proxy chain includes a server from `servers` and uses SSL settings
  // (HTTPS or QUIC), refresh every group.
  bool proxy_matches = false;
  for (const ProxyServer& proxy_server : GetProxyChain().proxy_servers()) {
    if (proxy_server.is_secure_http_like() &&
        servers.contains(proxy_server.host_port_pair())) {
      proxy_matches = true;
    }
  }

  bool refreshed_any = false;
  for (auto it = group_map_.begin(); it != group_map_.end();) {
    if (proxy_matches ||
        (GURL::SchemeIsCryptographic(it->first.destination().scheme()) &&
         servers.contains(
             HostPortPair::FromSchemeHostPort(it->first.destination())))) {
      refreshed_any = true;
      // Note this call may destroy the group and invalidate |to_refresh|.
      it = RefreshGroup(it, now, kSslConfigChanged);
    } else {
      ++it;
    }
  }

  if (refreshed_any) {
    // Check to see if any group can use the freed up socket slots. It would be
    // more efficient to give the slots to the refreshed groups, if the still
    // exists and need them, but this should be rare enough that it doesn't
    // matter. This will also make sure the slots are given to the group with
    // the highest priority request without an assigned ConnectJob.
    CheckForStalledSocketGroups();
  }
}

bool TransportClientSocketPool::HasGroup(const GroupId& group_id) const {
  return group_map_.contains(group_id);
}

void TransportClientSocketPool::CleanupIdleSockets(
    bool force,
    const char* net_log_reason_utf8) {
  if (idle_socket_count_ == 0)
    return;

  // Current time value. Retrieving it once at the function start rather than
  // inside the inner loop, since it shouldn't change by any meaningful amount.
  base::TimeTicks now = base::TimeTicks::Now();

  for (auto i = group_map_.begin(); i != group_map_.end();) {
    Group* group = &i->second;
    CHECK(group);
    CleanupIdleSocketsInGroup(force, group, now, net_log_reason_utf8);
    // Delete group if no longer needed.
    if (group->IsEmpty()) {
      i = RemoveGroup(i);
    } else {
      ++i;
    }
  }
}

bool TransportClientSocketPool::CloseOneIdleConnectionInHigherLayeredPool() {
  // This pool doesn't have any idle sockets. It's possible that a pool at a
  // higher layer is holding one of this sockets active, but it's actually idle.
  // Query the higher layers.
  for (HigherLayeredPool* higher_pool : higher_pools_) {
    if (higher_pool->CloseOneIdleConnection())
      return true;
  }
  return false;
}

void TransportClientSocketPool::CleanupIdleSocketsInGroup(
    bool force,
    Group* group,
    const base::TimeTicks& now,
    const char* net_log_reason_utf8) {
  // If |force| is true, a reason must be provided.
  DCHECK(!force || net_log_reason_utf8);

  auto idle_socket_it = group->mutable_idle_sockets()->begin();
  while (idle_socket_it != group->idle_sockets().end()) {
    const char* reason_for_closing_socket = net_log_reason_utf8;
    base::TimeDelta timeout = idle_socket_it->socket->WasEverUsed()
                                  ? used_idle_socket_timeout_
                                  : unused_idle_socket_timeout_;
    const bool expired = TransportIdlePolicy::IsExpired(
        (now - idle_socket_it->start_time).InMicroseconds(),
        timeout.InMicroseconds());
    const int32_t usability =
        ObserveIdleUsability(idle_socket_it->socket.get());
    const int32_t decision =
        TransportIdlePolicy::Cleanup(force, expired, usability);
    switch (decision) {
      case 0:  // Keep.
      case 1:  // Forced flush retains the supplied reason.
        break;
      case 2:
        reason_for_closing_socket = kIdleTimeLimitExpired;
        break;
      case 3:
        reason_for_closing_socket = kRemoteSideClosedConnection;
        break;
      case 4:
        reason_for_closing_socket = kDataReceivedUnexpectedly;
        break;
      default:
        NOTREACHED();
    }
    const bool should_clean_up = decision != 0;

    if (should_clean_up) {
      DCHECK(reason_for_closing_socket);
      idle_socket_it->socket->NetLog().AddEventWithStringParams(
          NetLogEventType::SOCKET_POOL_CLOSING_SOCKET, "reason",
          reason_for_closing_socket);
      QueueDestroySocket(std::move(idle_socket_it->socket));
      idle_socket_it = group->mutable_idle_sockets()->erase(idle_socket_it);
      DecrementIdleCount();
      UpdateExpandabilityAfterRelease();
    } else {
      DCHECK(!reason_for_closing_socket);
      ++idle_socket_it;
    }
  }
}

TransportClientSocketPool::Group* TransportClientSocketPool::GetOrCreateGroup(
    const GroupId& group_id) {
  return &group_map_.try_emplace(group_id, group_id, this).first->second;
}

void TransportClientSocketPool::RemoveGroup(const GroupId& group_id) {
  auto it = group_map_.find(group_id);
  CHECK(it != group_map_.end());

  RemoveGroup(it);
}

TransportClientSocketPool::GroupMap::iterator
TransportClientSocketPool::RemoveGroup(GroupMap::iterator it) {
  return group_map_.erase(it);
}

void TransportClientSocketPool::IncrementIdleCount() {
  ++idle_socket_count_;
}

void TransportClientSocketPool::DecrementIdleCount() {
  --idle_socket_count_;
}

void TransportClientSocketPool::ReleaseSocket(
    const GroupId& group_id,
    std::unique_ptr<StreamSocket> socket,
    int64_t group_generation) {
  auto i = group_map_.find(group_id);
  CHECK(i != group_map_.end());

  Group* group = &i->second;

  CHECK_GT(handed_out_socket_count_, 0u);
  handed_out_socket_count_--;

  CHECK_GT(group->active_socket_count(), 0u);
  group->DecrementActiveSocketCount();

  UpdateExpandabilityAfterRelease();

  int32_t decision =
      TransportIdlePolicy::ReleaseStep(0, socket->IsConnectedAndIdle());
  switch (decision) {
    case 1:
      decision =
          TransportIdlePolicy::ReleaseStep(decision, socket->IsConnected());
      break;
    case 2:
      decision = TransportIdlePolicy::ReleaseStep(
          decision, group_generation == group->generation());
      break;
    default:
      NOTREACHED();
  }
  std::string_view not_reusable_reason;
  switch (decision) {
    case 10:
      break;
    case 11:
      not_reusable_reason = kClosedConnectionReturnedToPool;
      break;
    case 12:
      not_reusable_reason = kDataReceivedUnexpectedly;
      break;
    case 13:
      not_reusable_reason = kSocketGenerationOutOfDate;
      break;
    default:
      NOTREACHED();
  }
  const bool can_resuse_socket = decision == 10;

  if (can_resuse_socket) {
    DCHECK(not_reusable_reason.empty());

    // Add it to the idle list.
    AddIdleSocket(std::move(socket), group);
    OnAvailableSocketSlot(group_id, group);
  } else {
    DCHECK(!not_reusable_reason.empty());

    socket->NetLog().AddEventWithStringParams(
        NetLogEventType::SOCKET_POOL_CLOSING_SOCKET, "reason",
        not_reusable_reason);
    if (group->IsEmpty())
      RemoveGroup(i);
    QueueDestroySocket(std::move(socket));
  }

  CheckForStalledSocketGroups();
}

void TransportClientSocketPool::CheckForStalledSocketGroups() {
  // Loop until there's nothing more to do.
  while (true) {
    // If we have idle sockets, see if we can give one to the top-stalled group.
    Group* top_group = nullptr;
    GroupId top_group_id;
    if (!FindTopStalledGroup(&top_group, &top_group_id))
      return;

    if (Expandability() == SocketPoolExpandability::kCapped) {
      if (idle_socket_count_ > 0) {
        CloseOneIdleSocketExceptInGroup(nullptr);
      } else {
        // We can't activate more sockets since we're already at our global
        // limit.
        return;
      }
    }

    // Note that this may delete top_group.
    OnAvailableSocketSlot(top_group_id, top_group);
  }
}

// Search for the highest priority pending request, amongst the groups that
// are not at the |max_sockets_per_group_| limit. Note: for requests with
// the same priority, the winner is based on group hash ordering (and not
// insertion order).
bool TransportClientSocketPool::FindTopStalledGroup(Group** group,
                                                    GroupId* group_id) {
  CHECK(group);
  CHECK(group_id);
  static_assert(MINIMUM_PRIORITY == 0 && MAXIMUM_PRIORITY < 16);
  constexpr size_t kBatchSize = 16;
  std::array<Group*, kBatchSize> candidates;
  std::array<const GroupId*, kBatchSize> ids;
  Group* top_group = nullptr;
  const GroupId* top_group_id = nullptr;
  int32_t top_priority = -1;
  uint64_t priorities = 0;
  uint32_t count = 0;
  auto select_batch = [&]() {
    if (!count)
      return;
    int32_t selected = SelectStalledGroupBatch(priorities, count, top_priority);
    CHECK_GE(selected, -1);
    CHECK_LT(selected, static_cast<int32_t>(count));
    if (selected >= 0) {
      top_group = candidates[selected];
      top_group_id = ids[selected];
      top_priority = (priorities >> (selected * 4)) & 0xf;
    }
    priorities = 0;
    count = 0;
  };
  for (auto& it : group_map_) {
    Group* curr_group = &it.second;
    if (!curr_group->has_unbound_requests() ||
        !curr_group->CanUseAdditionalSocketSlot(max_sockets_per_group_)) {
      continue;
    }
    candidates[count] = curr_group;
    ids[count] = &it.first;
    priorities |= static_cast<uint64_t>(curr_group->TopPendingPriority())
                  << (count * 4);
    if (++count == kBatchSize)
      select_batch();
  }
  select_batch();
  if (!top_group)
    return false;
  *group = top_group;
  *group_id = *top_group_id;
  return true;
}

void TransportClientSocketPool::OnIPAddressChanged(
    NetworkChangeNotifier::IPAddressChangeType change_type) {
  DCHECK(cleanup_on_ip_address_change_);

  // Ignore changes to randomly generated IPv6 temporary addresses.
  if (base::FeatureList::IsEnabled(
          net::features::kMaintainConnectionsOnIpv6TempAddrChange) &&
      change_type == NetworkChangeNotifier::IP_ADDRESS_CHANGE_IPV6_TEMPADDR) {
    return;
  }

  FlushWithError(ERR_NETWORK_CHANGED, kNetworkChanged);
}

void TransportClientSocketPool::FlushWithError(
    int error,
    const char* net_log_reason_utf8) {
  CancelAllConnectJobs();
  CloseIdleSockets(net_log_reason_utf8);
  CancelAllRequestsWithError(error);
  for (auto& group : group_map_) {
    group.second.IncrementGeneration();
  }
  ResetExpandability();
}

void TransportClientSocketPool::RemoveConnectJob(ConnectJob* job,
                                                 Group* group) {
  CHECK_GT(connecting_socket_count_, 0u);
  connecting_socket_count_--;

  DCHECK(group);
  group->RemoveUnboundJob(job);
}

void TransportClientSocketPool::OnAvailableSocketSlot(const GroupId& group_id,
                                                      Group* group) {
  DCHECK(group_map_.contains(group_id));
  if (group->IsEmpty()) {
    RemoveGroup(group_id);
  } else if (group->has_unbound_requests()) {
    ProcessPendingRequest(group_id, group);
  }
}

void TransportClientSocketPool::ProcessPendingRequest(const GroupId& group_id,
                                                      Group* group) {
  const Request* next_request = group->GetNextUnboundRequest();
  DCHECK(next_request);

  // If the group has no idle sockets, and can't make use of an additional slot,
  // either because it's at the limit or because it's at the socket per group
  // limit, then there's nothing to do.
  if (group->idle_sockets().empty() &&
      !group->CanUseAdditionalSocketSlot(max_sockets_per_group_)) {
    return;
  }

  int rv = RequestSocketInternal(
      group_id, *next_request,
      /*preconnect_done_closure=*/OnConnectJobCompleteCallback());
  if (rv != ERR_IO_PENDING) {
    std::unique_ptr<Request> request = group->PopNextUnboundRequest();
    DCHECK(request);
    if (group->IsEmpty())
      RemoveGroup(group_id);

    request->net_log().EndEventWithNetErrorCode(NetLogEventType::SOCKET_POOL,
                                                rv);
    InvokeUserCallbackLater(request->handle(), request->release_callback(), rv,
                            request->socket_tag());
  }
}

void TransportClientSocketPool::HandOutSocket(
    std::unique_ptr<StreamSocket> socket,
    ClientSocketHandle::SocketReuseType reuse_type,
    const LoadTimingInfo::ConnectTiming& connect_timing,
    std::optional<ResolutionDetails> resolution_details,
    ClientSocketHandle* handle,
    base::TimeDelta idle_time,
    Group* group,
    const NetLogWithSource& net_log) {
  DCHECK(socket);
  handle->SetSocket(std::move(socket));
  handle->set_reuse_type(reuse_type);
  handle->set_idle_time(idle_time);
  handle->set_group_generation(group->generation());
  handle->set_connect_timing(connect_timing);
  handle->set_resolution_details(std::move(resolution_details));

  if (reuse_type == StreamSocketHandle::SocketReuseType::kReusedIdle) {
    net_log.AddEventWithIntParams(
        NetLogEventType::SOCKET_POOL_REUSED_AN_EXISTING_SOCKET, "idle_ms",
        static_cast<int>(idle_time.InMilliseconds()));
  }

  net_log.AddEventReferencingSource(
      NetLogEventType::SOCKET_POOL_BOUND_TO_SOCKET,
      handle->socket()->NetLog().source());

  handed_out_socket_count_++;
  group->IncrementActiveSocketCount();
}

void TransportClientSocketPool::AddIdleSocket(
    std::unique_ptr<StreamSocket> socket,
    Group* group) {
  DCHECK(socket);
  IdleSocket idle_socket;
  idle_socket.socket = std::move(socket);
  idle_socket.start_time = base::TimeTicks::Now();

  group->mutable_idle_sockets()->push_back(std::move(idle_socket));
  IncrementIdleCount();
}

void TransportClientSocketPool::CancelAllConnectJobs() {
  for (auto i = group_map_.begin(); i != group_map_.end();) {
    Group* group = &i->second;
    connecting_socket_count_ -= group->jobs().size();
    group->RemoveAllUnboundJobs();

    // Delete group if no longer needed.
    if (group->IsEmpty()) {
      i = RemoveGroup(i);
    } else {
      ++i;
    }
  }
}

void TransportClientSocketPool::CancelAllRequestsWithError(int error) {
  for (auto i = group_map_.begin(); i != group_map_.end();) {
    Group* group = &i->second;

    while (true) {
      std::unique_ptr<Request> request = group->PopNextUnboundRequest();
      if (!request)
        break;
      InvokeUserCallbackLater(request->handle(), request->release_callback(),
                              error, request->socket_tag());
    }

    // Mark bound connect jobs as needing to fail. Can't fail them immediately
    // because they may have access to objects owned by the ConnectJob, and
    // could access them if a user callback invocation is queued. It would also
    // result in the consumer handling two messages at once, which in general
    // isn't safe for a lot of code.
    group->SetPendingErrorForAllBoundRequests(error);

    // Delete group if no longer needed.
    if (group->IsEmpty()) {
      i = RemoveGroup(i);
    } else {
      ++i;
    }
  }
}

bool TransportClientSocketPool::CloseOneIdleSocketExceptInGroup(
    const Group* exception_group) {
  CHECK_GT(idle_socket_count_, 0u);

  for (auto i = group_map_.begin(); i != group_map_.end(); ++i) {
    Group* group = &i->second;
    if (exception_group == group)
      continue;
    std::list<IdleSocket>* idle_sockets = group->mutable_idle_sockets();

    if (!idle_sockets->empty()) {
      QueueDestroySocket(std::move(idle_sockets->front().socket));
      idle_sockets->pop_front();
      DecrementIdleCount();
      if (group->IsEmpty())
        RemoveGroup(i);
      // As a socket was released, the expandability should be updated to
      // reflect this.
      UpdateExpandabilityAfterRelease();
      return true;
    }
  }

  return false;
}

void TransportClientSocketPool::OnConnectJobComplete(Group* group,
                                                     int result,
                                                     ConnectJob* job) {
  DCHECK_NE(ERR_IO_PENDING, result);
  DCHECK(group_map_.find(group->group_id()) != group_map_.end());
  DCHECK_EQ(group, &group_map_.find(group->group_id())->second);
  DCHECK(result != OK || job->socket() != nullptr);

  // Check if the ConnectJob is already bound to a Request. If so, result is
  // returned to that specific request.
  std::optional<Group::BoundRequest> bound_request =
      group->FindAndRemoveBoundRequestForConnectJob(job);
  Request* request = nullptr;
  std::unique_ptr<Request> owned_request;
  if (bound_request) {
    --connecting_socket_count_;

    // If the socket pools were previously flushed with an error, return that
    // error to the bound request and discard the socket.
    if (bound_request->pending_error != OK) {
      InvokeUserCallbackLater(bound_request->request->handle(),
                              bound_request->request->release_callback(),
                              bound_request->pending_error,
                              bound_request->request->socket_tag());
      bound_request->request->net_log().EndEventWithNetErrorCode(
          NetLogEventType::SOCKET_POOL, bound_request->pending_error);
      UpdateExpandabilityAfterRelease();
      OnAvailableSocketSlot(group->group_id(), group);
      CheckForStalledSocketGroups();
      return;
    }

    // If the ConnectJob is from a previous generation, add the request back to
    // the group, and kick off another request. The socket will be discarded.
    if (bound_request->generation != group->generation()) {
      group->InsertUnboundRequest(std::move(bound_request->request));
      UpdateExpandabilityAfterRelease();
      OnAvailableSocketSlot(group->group_id(), group);
      CheckForStalledSocketGroups();
      return;
    }

    request = bound_request->request.get();
  } else {
    // In this case, RemoveConnectJob(job, _) must be called before exiting this
    // method. Otherwise, |job| will be leaked.
    owned_request = group->PopNextUnboundRequest();
    request = owned_request.get();

    if (!request) {
      if (result == OK)
        AddIdleSocket(job->PassSocket(), group);
      RemoveConnectJob(job, group);
      if (result != OK) {
        UpdateExpandabilityAfterRelease();
      }
      OnAvailableSocketSlot(group->group_id(), group);
      CheckForStalledSocketGroups();
      return;
    }

    LogBoundConnectJobToRequest(job->net_log().source(), *request);
  }

  // The case where there's no request is handled above.
  DCHECK(request);

  if (result != OK)
    request->handle()->SetAdditionalErrorState(job);
  if (job->socket()) {
    HandOutSocket(
        job->PassSocket(), StreamSocketHandle::SocketReuseType::kUnused,
        job->connect_timing(), job->GetResolutionDetails(), request->handle(),
        base::TimeDelta(), group, request->net_log());
  }
  request->net_log().EndEventWithNetErrorCode(NetLogEventType::SOCKET_POOL,
                                              result);
  InvokeUserCallbackLater(request->handle(), request->release_callback(),
                          result, request->socket_tag());
  if (!bound_request) {
    RemoveConnectJob(job, group);
  }
  // If no socket was handed out, there's a new socket slot available.
  if (!request->handle()->socket()) {
    UpdateExpandabilityAfterRelease();
    OnAvailableSocketSlot(group->group_id(), group);
    CheckForStalledSocketGroups();
  }
}

void TransportClientSocketPool::OnNeedsProxyAuth(
    Group* group,
    const HttpResponseInfo& response,
    HttpAuthController* auth_controller,
    base::OnceClosure restart_with_auth_callback,
    ConnectJob* job) {
  DCHECK(group_map_.find(group->group_id()) != group_map_.end());
  DCHECK_EQ(group, &group_map_.find(group->group_id())->second);

  const Request* request = group->BindRequestToConnectJob(job);
  // If can't bind the ConnectJob to a request, treat this as a ConnectJob
  // failure.
  if (!request) {
    OnConnectJobComplete(group, ERR_PROXY_AUTH_REQUESTED, job);
    return;
  }

  request->proxy_auth_callback().Run(response, auth_controller,
                                     std::move(restart_with_auth_callback));
}

void TransportClientSocketPool::InvokeUserCallbackLater(
    ClientSocketHandle* handle,
    CompletionOnceCallback callback,
    int rv,
    const SocketTag& socket_tag) {
  CHECK(!pending_callback_map_.contains(handle));
  pending_callback_map_[handle] = CallbackResultPair(std::move(callback), rv);
  if (rv == OK) {
    handle->socket()->ApplySocketTag(socket_tag);
  }
  base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
      FROM_HERE, base::BindOnce(&TransportClientSocketPool::InvokeUserCallback,
                                weak_factory_.GetWeakPtr(),
                                // This is safe as `handle` is checked against a
                                // map to verify it's alive before dereference.
                                // This code path must only be reachable by
                                // `handle`s that have had Init called.
                                base::UnsafeDangling(handle)));
}

void TransportClientSocketPool::InvokeUserCallback(
    MayBeDangling<ClientSocketHandle> handle) {
  auto it = pending_callback_map_.find(handle);

  // Exit if the request has already been cancelled.
  if (it == pending_callback_map_.end())
    return;

  CHECK(!handle->is_initialized());
  CompletionOnceCallback callback = std::move(it->second.callback);
  int result = it->second.result;
  pending_callback_map_.erase(it);
  std::move(callback).Run(result);
}

void TransportClientSocketPool::TryToCloseSocketsInLayeredPools() {
  while (IsStalled()) {
    // Closing a socket will result in calling back into |this| to use the freed
    // socket slot, so nothing else is needed.
    if (!CloseOneIdleConnectionInHigherLayeredPool())
      return;
  }
}

TransportClientSocketPool::GroupMap::iterator
TransportClientSocketPool::RefreshGroup(GroupMap::iterator it,
                                        const base::TimeTicks& now,
                                        const char* net_log_reason_utf8) {
  Group* group = &it->second;
  CHECK(group);
  CleanupIdleSocketsInGroup(true /* force */, group, now, net_log_reason_utf8);

  connecting_socket_count_ -= group->jobs().size();
  group->RemoveAllUnboundJobs();

  // Otherwise, prevent reuse of existing sockets.
  group->IncrementGeneration();

  // Delete group if no longer needed.
  if (group->IsEmpty()) {
    return RemoveGroup(it);
  }
  return ++it;
}

void TransportClientSocketPool::QueueDestroySocket(
    std::unique_ptr<StreamSocket> socket) {
  if (GetProxyChain().is_direct()) {
    return;
  }
  if (sockets_queued_for_destruction_.empty()) {
    base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
        FROM_HERE,
        base::BindOnce(&TransportClientSocketPool::DestroyQueuedSockets,
                       weak_factory_.GetWeakPtr()));
  }
  sockets_queued_for_destruction_.emplace_back(std::move(socket));
}

void TransportClientSocketPool::DestroyQueuedSockets() {
  // Move into a local vector before destroying elements in case a socket's
  // destructor reentrantly calls QueueDestroySocket().
  std::vector<std::unique_ptr<StreamSocket>> sockets =
      std::move(sockets_queued_for_destruction_);
}

void TransportClientSocketPool::OnPreconnectConnectJobComplete(
    PreconnectCompletionCallback callback,
    const GroupId& group_id,
    scoped_refptr<SocketParams> socket_params,
    const std::optional<NetworkTrafficAnnotationTag>& proxy_annotation_tag,
    const NetLogWithSource& net_log,
    std::vector<int> results) {
  using Action = PreconnectCompletionAction;
  auto action = PreconnectCompletionStep(
      Action::kCheckPropagationEnabled,
      base::FeatureList::IsEnabled(
          net::features::kEnableErrorCodePropagationForPreconnect));
  std::unique_ptr<ClientSocketHandle> handle;
  for (;;) {
    switch (action) {
      case Action::kCombineResults: {
        CHECK(!results.empty());
        // TODO(crbug.com/453308537): Consider more sophisticated error code
        // propagation logic.
        int result = results.front();
        for (size_t i = 1; i < results.size(); ++i) {
          result = CombinePreconnectResults(result, results[i]);
        }
        action = PreconnectCompletionStep(action, result);
        break;
      }
      case Action::kCheckActiveSocket:
        action = PreconnectCompletionStep(action, HasActiveSocket(group_id));
        break;
      case Action::kCheckIdleSockets:
        // An actual request may have retrieved the socket before this callback.
        action = PreconnectCompletionStep(
            action, IdleSocketCountInGroup(group_id) > 0);
        break;
      case Action::kInitHandle: {
        handle = std::make_unique<ClientSocketHandle>();
        // Init can discard a timed-out or unusable idle socket and return
        // ERR_IO_PENDING even when the group had an idle socket above.
        int rv = handle->Init(
            group_id, std::move(socket_params), proxy_annotation_tag, IDLE,
            SocketTag(), ClientSocketPool::RespectLimits::ENABLED,
            base::DoNothing(), ProxyAuthCallback(), this, net_log);
        action = PreconnectCompletionStep(action, rv);
        break;
      }
      case Action::kFail:
        handle.reset();
        [[fallthrough]];
      case Action::kSucceed:
        base::SingleThreadTaskRunner::GetCurrentDefault()->PostTask(
            FROM_HERE,
            base::BindOnce(std::move(callback), action == Action::kSucceed,
                           std::move(handle)));
        return;
      default:
        NOTREACHED();
    }
  }
}

TransportClientSocketPool::Group::Group(
    const GroupId& group_id,
    TransportClientSocketPool* client_socket_pool)
    : group_id_(group_id), client_socket_pool_(client_socket_pool) {}

TransportClientSocketPool::Group::~Group() {
  DCHECK_EQ(0u, never_assigned_job_count());
  DCHECK_EQ(0u, unassigned_job_count());
  DCHECK(unbound_requests_.empty());
  DCHECK(jobs_.empty());
  DCHECK(bound_requests_.empty());
}

void TransportClientSocketPool::Group::OnConnectJobComplete(int result,
                                                            ConnectJob* job) {
  DCHECK_NE(ERR_IO_PENDING, result);
  client_socket_pool_->OnConnectJobComplete(this, result, job);
}

void TransportClientSocketPool::Group::OnNeedsProxyAuth(
    const HttpResponseInfo& response,
    HttpAuthController* auth_controller,
    base::OnceClosure restart_with_auth_callback,
    ConnectJob* job) {
  client_socket_pool_->OnNeedsProxyAuth(this, response, auth_controller,
                                        std::move(restart_with_auth_callback),
                                        job);
}

void TransportClientSocketPool::Group::StartBackupJobTimer(
    const GroupId& group_id) {
  // Only allow one timer to run at a time.
  using Action = BackupTimerAction;
  if (BackupTimerStep(Action::kCheckTimerRunning, BackupJobTimerIsRunning()) !=
      Action::kArmTimer) {
    return;
  }

  // Unretained here is okay because |backup_job_timer_| is
  // automatically cancelled when it's destroyed.
  backup_job_timer_.Start(FROM_HERE,
                          client_socket_pool_->ConnectRetryInterval(),
                          base::BindOnce(&Group::OnBackupJobTimerFired,
                                         base::Unretained(this), group_id));
}

bool TransportClientSocketPool::Group::BackupJobTimerIsRunning() const {
  return backup_job_timer_.IsRunning();
}

bool TransportClientSocketPool::Group::TryToUseNeverAssignedConnectJob() {
  SanityCheck();

  return unbound_requests_.ClaimPreconnect();
}

void TransportClientSocketPool::Group::AddJob(std::unique_ptr<ConnectJob> job,
                                              bool is_preconnect) {
  SanityCheck();

  jobs_.push_back(std::move(job));
  TryToAssignUnassignedJob(jobs_.back().get(), is_preconnect);

  SanityCheck();
}

std::unique_ptr<ConnectJob> TransportClientSocketPool::Group::RemoveUnboundJob(
    ConnectJob* job) {
  SanityCheck();

  // Check that |job| is in the list.
  auto it = std::ranges::find(jobs_, job, &std::unique_ptr<ConnectJob>::get);
  CHECK(it != jobs_.end());

  // Check if |job| is in the unassigned jobs list. If so, remove it.
  auto it2 = std::ranges::find(unassigned_jobs_, job);
  if (it2 != unassigned_jobs_.end()) {
    unassigned_jobs_.erase(it2);
  } else {
    // Otherwise, |job| must be assigned to some Request. Unassign it, then
    // try to replace it with another job if possible (either by taking an
    // unassigned job or stealing from another request, if any requests after it
    // have a job).
    const uint64_t token = FindUnboundRequestWithJob(job);
    DCHECK_NE(token, 0u);
    Request* request = unbound_requests_.Lookup(token);
    request->ReleaseJob();
    DCHECK_GT(jobs_.size(), unassigned_jobs_.size());
    // The removed job remains in jobs_ until reassignment completes.
    ApplyAssignment(token, unbound_requests_.Hole(
                               token, jobs_.size() - unassigned_jobs_.size() - 1,
                               unassigned_jobs_.size()));
  }
  std::unique_ptr<ConnectJob> owned_job = std::move(*it);
  jobs_.erase(it);

  unbound_requests_.TrimPreconnectClaims(jobs_.size());

  // If we've got no more jobs for this group, then we no longer need a
  // backup job either.
  if (jobs_.empty()) {
    DCHECK(unassigned_jobs_.empty());
    backup_job_timer_.Stop();
  }

  SanityCheck();
  return owned_job;
}

void TransportClientSocketPool::Group::OnBackupJobTimerFired(
    const GroupId& group_id) {
  using Action = BackupTimerAction;
  auto action = BackupTimerStep(Action::kCheckJobsEmpty, jobs_.empty());
  while (action != Action::kCreateJob) {
    switch (action) {
      case Action::kCheckEstablished:
        // Backup jobs are for establishing the initial TCP connection.
        // TODO(crbug.com/41440018): Use callbacks to arm the timer after DNS
        // resolves and stop it once the connection is established.
        action =
            BackupTimerStep(action, jobs_.front()->HasEstablishedConnection());
        break;
      case Action::kCheckPoolCapped:
        action = BackupTimerStep(
            action, client_socket_pool_->Expandability() ==
                        SocketPoolExpandability::kCapped);
        break;
      case Action::kCheckGroupSlot:
        action = BackupTimerStep(
            action,
            HasAvailableSocketSlot(client_socket_pool_->max_sockets_per_group_));
        break;
      case Action::kCheckResolvingHost:
        action = BackupTimerStep(
            action, jobs_.front()->GetLoadState() == LOAD_STATE_RESOLVING_HOST);
        break;
      case Action::kCheckRequestsEmpty:
        action = BackupTimerStep(action, unbound_requests_.empty());
        break;
      case Action::kCheckTimerRunning:
        StartBackupJobTimer(group_id);
        return;
      case Action::kStop:
        return;
      case Action::kNoJobs:
        // Removing the last job should have stopped the timer.
        NOTREACHED();
      default:
        NOTREACHED();
    }
  }

  Request* request = unbound_requests_.Lookup(unbound_requests_.At(0));
  std::unique_ptr<ConnectJob> owned_backup_job =
      client_socket_pool_->CreateConnectJob(
          group_id, request->socket_params(), request->proxy_annotation_tag(),
          request->priority(), request->socket_tag(), this);
  owned_backup_job->net_log().AddEvent(
      NetLogEventType::SOCKET_POOL_CONNECT_JOB_CREATED, [&] {
        return NetLogCreateConnectJobParams(true /* backup_job */, &group_id_);
      });
  ConnectJob* backup_job = owned_backup_job.get();
  AddJob(std::move(owned_backup_job), false);
  client_socket_pool_->connecting_socket_count_++;
  int rv = backup_job->Connect();
  if (rv != ERR_IO_PENDING) {
    client_socket_pool_->OnConnectJobComplete(this, rv, backup_job);
  }
}

void TransportClientSocketPool::Group::SanityCheck() const {
#if DCHECK_IS_ON()
  DCHECK_LE(never_assigned_job_count(), jobs_.size());
  DCHECK_LE(unassigned_job_count(), jobs_.size());
  DCHECK_EQ(unassigned_jobs_.empty(), jobs_.size() <= unbound_requests_.size());
  const size_t num_assigned_jobs = jobs_.size() - unassigned_jobs_.size();
  const auto tokens = unbound_requests_.Snapshot();
  DCHECK_EQ(tokens.size(), unbound_requests_.size());
  DCHECK_LE(num_assigned_jobs, tokens.size());
  for (size_t i = 0; i < tokens.size(); ++i) {
    Request* request = unbound_requests_.Lookup(tokens[i]);
    DCHECK(request);
    if (i < num_assigned_jobs) {
      ConnectJob* job = request->job();
      DCHECK(job);
      DCHECK(!std::ranges::contains(unassigned_jobs_, job));
      DCHECK(std::ranges::contains(jobs_, job, &std::unique_ptr<ConnectJob>::get));
      for (size_t j = i + 1; j < num_assigned_jobs; ++j) {
        ConnectJob* other = unbound_requests_.Lookup(tokens[j])->job();
        DCHECK(other);
        DCHECK_NE(job, other);
      }
      DCHECK_EQ(request->priority(), job->priority());
    } else {
      DCHECK(!request->job());
    }
  }
  for (auto it = unassigned_jobs_.begin(); it != unassigned_jobs_.end(); ++it) {
    ConnectJob* job = *it;
    DCHECK(std::ranges::contains(jobs_, job, &std::unique_ptr<ConnectJob>::get));
    for (auto it2 = std::next(it); it2 != unassigned_jobs_.end(); ++it2)
      DCHECK_NE(job, *it2);
    DCHECK(!std::ranges::contains(bound_requests_, job,
                                  [](const BoundRequest& bound_request) {
                                    return bound_request.connect_job.get();
                                  }));
  }
#endif
}

void TransportClientSocketPool::Group::RemoveAllUnboundJobs() {
  SanityCheck();

  // Remove jobs from any requests that have them.
  if (!unbound_requests_.empty()) {
    for (uint64_t token : unbound_requests_.SnapshotPrefix(
             jobs_.size() - unassigned_jobs_.size())) {
      Request* request = unbound_requests_.Lookup(token);
      if (!request->job())
        break;
      request->ReleaseJob();
    }
  }
  unassigned_jobs_.clear();
  unbound_requests_.TrimPreconnectClaims(0);

  // Diagnostics check for crbug.com/1231248. `Group`s are deleted only on
  // removal from `TransportClientSocketPool::group_map_`, so if this check
  // fails, `this` has been deleted, likely through some reentrancy issue.
  CHECK(client_socket_pool_->HasGroup(group_id_));

  // Delete active jobs.
  jobs_.clear();
  // Stop backup job timer.
  backup_job_timer_.Stop();

  SanityCheck();
}

size_t TransportClientSocketPool::Group::ConnectJobCount() const {
  return bound_requests_.size() + jobs_.size();
}

ConnectJob* TransportClientSocketPool::Group::GetConnectJobForHandle(
    const ClientSocketHandle* handle) const {
  // Search through bound requests for |handle|.
  for (const auto& bound_pair : bound_requests_) {
    if (handle == bound_pair.request->handle())
      return bound_pair.connect_job.get();
  }

  // Search through the unbound requests that have corresponding jobs for a
  // request with |handle|.
  const uint64_t token = unbound_requests_.FindIf(
      [handle](const Request& request) { return request.handle() == handle; });
  return token ? unbound_requests_.Lookup(token)->job() : nullptr;
}

void TransportClientSocketPool::Group::InsertUnboundRequest(
    std::unique_ptr<Request> request) {
  SanityCheck();
  DCHECK(!request->job());
  const RequestPriority priority = request->priority();
  const bool respect = request->respect_limits() == RespectLimits::ENABLED;
  if (!respect)
    DCHECK_EQ(priority, MAXIMUM_PRIORITY);
  const auto action = unbound_requests_.Insert(
      std::move(request), static_cast<uint8_t>(priority), respect,
      jobs_.size() - unassigned_jobs_.size(), unassigned_jobs_.size());
  DCHECK(!unbound_requests_.empty());
  ApplyAssignment(action.token, action);
  SanityCheck();
}

const TransportClientSocketPool::Request*
TransportClientSocketPool::Group::GetNextUnboundRequest() const {
  return unbound_requests_.empty()
             ? nullptr
             : unbound_requests_.Lookup(unbound_requests_.At(0));
}

std::unique_ptr<TransportClientSocketPool::Request>
TransportClientSocketPool::Group::PopNextUnboundRequest() {
  if (unbound_requests_.empty())
    return nullptr;
  return RemoveUnboundRequest(unbound_requests_.At(0));
}

std::unique_ptr<TransportClientSocketPool::Request>
TransportClientSocketPool::Group::FindAndRemoveUnboundRequest(
    ClientSocketHandle* handle) {
  const uint64_t token = unbound_requests_.FindIf(
      [handle](const Request& request) { return request.handle() == handle; });
  if (!token)
    return nullptr;
  DCHECK_EQ(static_cast<RequestPriority>(unbound_requests_.Priority(token)),
            unbound_requests_.Lookup(token)->priority());
  return RemoveUnboundRequest(token);
}

void TransportClientSocketPool::Group::SetPendingErrorForAllBoundRequests(
    int pending_error) {
  for (auto& bound_request : bound_requests_) {
    // Earlier errors take precedence.
    if (bound_request.pending_error == OK)
      bound_request.pending_error = pending_error;
  }
}

const TransportClientSocketPool::Request*
TransportClientSocketPool::Group::BindRequestToConnectJob(
    ConnectJob* connect_job) {
  // Check if |job| is already bound to a Request.
  for (const auto& bound_pair : bound_requests_) {
    if (bound_pair.connect_job.get() == connect_job)
      return bound_pair.request.get();
  }

  // If not, try to bind it to a Request.
  const Request* request = GetNextUnboundRequest();
  // If there are no pending requests, or the highest priority request has no
  // callback to handle auth challenges, return nullptr.
  if (!request || request->proxy_auth_callback().is_null())
    return nullptr;

  // Otherwise, bind the ConnectJob to the Request.
  std::unique_ptr<Request> owned_request = PopNextUnboundRequest();
  DCHECK_EQ(owned_request.get(), request);
  std::unique_ptr<ConnectJob> owned_connect_job = RemoveUnboundJob(connect_job);
  LogBoundConnectJobToRequest(owned_connect_job->net_log().source(), *request);
  bound_requests_.emplace_back(BoundRequest(
      std::move(owned_connect_job), std::move(owned_request), generation()));
  return request;
}

std::optional<TransportClientSocketPool::Group::BoundRequest>
TransportClientSocketPool::Group::FindAndRemoveBoundRequestForConnectJob(
    ConnectJob* connect_job) {
  for (auto bound_pair = bound_requests_.begin();
       bound_pair != bound_requests_.end(); ++bound_pair) {
    if (bound_pair->connect_job.get() != connect_job)
      continue;
    BoundRequest ret = std::move(*bound_pair);
    bound_requests_.erase(bound_pair);
    return std::move(ret);
  }
  return std::nullopt;
}

std::unique_ptr<TransportClientSocketPool::Request>
TransportClientSocketPool::Group::FindAndRemoveBoundRequest(
    ClientSocketHandle* client_socket_handle) {
  for (auto bound_pair = bound_requests_.begin();
       bound_pair != bound_requests_.end(); ++bound_pair) {
    if (bound_pair->request->handle() != client_socket_handle)
      continue;
    std::unique_ptr<Request> request = std::move(bound_pair->request);
    bound_requests_.erase(bound_pair);
    return request;
  }
  return nullptr;
}

void TransportClientSocketPool::Group::SetPriority(ClientSocketHandle* handle,
                                                   RequestPriority priority) {
  const uint64_t token = unbound_requests_.FindIf(
      [handle](const Request& request) { return request.handle() == handle; });
  if (!token) {
    NOTREACHED();
  }
#if DCHECK_IS_ON()
  // RemoveUnboundRequest checked the original group only for a real change.
  if (unbound_requests_.Lookup(token)->priority() != priority)
    SanityCheck();
#endif
  auto node =
      unbound_requests_.DetachForPriority(token, static_cast<uint8_t>(priority));
  if (node.empty())
    return;
  Request* request = node.mapped().get();
  if (request->job())
    TryToAssignUnassignedJob(request->ReleaseJob());
  if (unbound_requests_.empty())
    backup_job_timer_.Stop();
  SanityCheck();
  DCHECK_EQ(request->respect_limits(), RespectLimits::ENABLED);
  request->set_priority(priority);
  // InsertUnboundRequest checked the group again before insertion.
  SanityCheck();
  const auto action = unbound_requests_.Finish(
      std::move(node), jobs_.size() - unassigned_jobs_.size(),
      unassigned_jobs_.size());
  DCHECK(!unbound_requests_.empty());
  ApplyAssignment(token, action);
  SanityCheck();
}

bool TransportClientSocketPool::Group::RequestWithHandleHasJobForTesting(
    const ClientSocketHandle* handle) const {
  SanityCheck();
  if (GetConnectJobForHandle(handle))
    return true;
  const uint64_t token = unbound_requests_.FindIf(
      [handle](const Request& request) { return request.handle() == handle; });
  if (token)
    return false;
  NOTREACHED();
}

TransportClientSocketPool::Group::BoundRequest::BoundRequest()
    : pending_error(OK) {}

TransportClientSocketPool::Group::BoundRequest::BoundRequest(
    std::unique_ptr<ConnectJob> connect_job,
    std::unique_ptr<Request> request,
    int64_t generation)
    : connect_job(std::move(connect_job)),
      request(std::move(request)),
      generation(generation),
      pending_error(OK) {}

TransportClientSocketPool::Group::BoundRequest::BoundRequest(
    BoundRequest&& other) = default;

TransportClientSocketPool::Group::BoundRequest&
TransportClientSocketPool::Group::BoundRequest::operator=(
    BoundRequest&& other) = default;

TransportClientSocketPool::Group::BoundRequest::~BoundRequest() = default;

std::unique_ptr<TransportClientSocketPool::Request>
TransportClientSocketPool::Group::RemoveUnboundRequest(uint64_t token) {
  SanityCheck();
  std::unique_ptr<Request> request = unbound_requests_.Remove(token);
  if (request->job())
    TryToAssignUnassignedJob(request->ReleaseJob());
  if (unbound_requests_.empty())
    backup_job_timer_.Stop();
  SanityCheck();
  return request;
}

uint64_t TransportClientSocketPool::Group::FindUnboundRequestWithJob(
    const ConnectJob* job) const {
  SanityCheck();
  const uint64_t token = unbound_requests_.FindIf(
      [job](const Request& request) { return request.job() == job; });
  if (!token)
    DCHECK(std::ranges::contains(unassigned_jobs_, job));
  return token;
}

void TransportClientSocketPool::Group::TryToAssignUnassignedJob(
    ConnectJob* job,
    bool added_preconnect) {
  unassigned_jobs_.push_back(job);
  const uint64_t token = unbound_requests_.Release(
      jobs_.size() - unassigned_jobs_.size(), unassigned_jobs_.size(),
      added_preconnect);
  if (!token)
    return;
  Request* request = unbound_requests_.Lookup(token);
  DCHECK(request);
  DCHECK(!request->job());
  request->AssignJob(unassigned_jobs_.back());
  unassigned_jobs_.pop_back();
}

void TransportClientSocketPool::Group::ApplyAssignment(
    uint64_t token, const RustRequestOrderReply& action) {
  Request* request = unbound_requests_.Lookup(token);
  DCHECK(request);
  DCHECK(!request->job());
  if (action.action == 0)
    return;
  if (action.action == 1) {
    request->AssignJob(unassigned_jobs_.front());
    unassigned_jobs_.pop_front();
    return;
  }
  CHECK_EQ(action.action, 2u);
  Request* donor = unbound_requests_.Lookup(action.donor);
  CHECK(donor);
  TransferJobBetweenRequests(donor, request);
}

void TransportClientSocketPool::Group::TransferJobBetweenRequests(
    TransportClientSocketPool::Request* source,
    TransportClientSocketPool::Request* dest) {
  DCHECK(!dest->job());
  DCHECK(source->job());
  dest->AssignJob(source->ReleaseJob());
}

}  // namespace net
