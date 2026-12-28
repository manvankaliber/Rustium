// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/address_sorter_posix.h"

#include <netinet/in.h>

#include <memory>
#include <optional>
#include <utility>
#include <vector>

#include "base/containers/span_rust.h"
#include "build/build_config.h"
#include "net/dns/dns_network_address_order.rs.h"

#if BUILDFLAG(IS_APPLE) || BUILDFLAG(IS_BSD)
#include <sys/socket.h>  // Must be included before ifaddrs.h.
#include <ifaddrs.h>
#include <net/if.h>
#include <string.h>
#include <sys/ioctl.h>
#include <netinet/in_var.h>
#endif

#include "base/compiler_specific.h"
#include "base/containers/span.h"
#include "base/containers/to_vector.h"
#include "base/containers/unique_ptr_adapters.h"
#include "base/feature_list.h"
#include "base/logging.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/weak_ptr.h"
#include "base/metrics/histogram_functions.h"
#include "base/time/time.h"
#include "net/base/features.h"
#include "net/base/ip_endpoint.h"
#include "net/base/net_errors.h"
#include "net/base/network_anonymization_key.h"
#include "net/base/network_handle.h"
#include "net/dns/connect_predictor.h"
#include "net/log/net_log_source.h"
#include "net/socket/client_socket_factory.h"
#include "net/socket/datagram_client_socket.h"

#if BUILDFLAG(IS_LINUX)
#include "net/base/address_tracker_linux.h"
#endif

namespace net {
namespace {
dns_address_order::Policy PolicyFor(const IPAddress& address) {
  return dns_address_order::policy(
      base::SpanToRustSlice(address.bytes().span()));
}

struct DestinationInfo {
  IPEndPoint endpoint;
  AddressSorterPosix::AddressScope scope;
  unsigned precedence;
  unsigned label;
  AddressSorterPosix::SourceAddressInfo src;
  std::unique_ptr<DatagramClientSocket> socket;
  size_t common_prefix_length = 0;
  bool failed = false;
  std::optional<IPAddress> source_address;
};

dns_address_order::Rank Rank(const DestinationInfo& destination) {
  return {
      .scope_match = destination.src.scope == destination.scope,
      .deprecated = destination.src.deprecated,
      .home = destination.src.home,
      .label_match = destination.src.label == destination.label,
      .precedence = destination.precedence,
      .native = destination.src.native,
      .scope = static_cast<uint32_t>(destination.scope),
      .family_size = destination.endpoint.address().size(),
      .prefix = destination.common_prefix_length,
  };
}

base::WeakPtr<ConnectPredictor::Partition> GetPartition(
    ConnectPredictor* connect_predictor,
    handles::NetworkHandle target_network,
    const NetworkAnonymizationKey& anonymization_key) {
  return connect_predictor ? connect_predictor->GetPartition(target_network,
                                                             anonymization_key)
                           : nullptr;
}

}  // namespace

class AddressSorterPosix::SortContext {
 public:
  SortContext(size_t in_num_endpoints,
              const NetworkAnonymizationKey& anonymization_key,
              handles::NetworkHandle target_network,
              AddressSorter::CallbackType callback,
              const AddressSorterPosix* sorter,
              base::WeakPtr<ConnectPredictor::Partition> partition,
              base::TimeTicks start_time)
      : progress_(dns_address_order::new_probe_batch(in_num_endpoints)),
        anonymization_key_(anonymization_key),
        target_network_(target_network),
        callback_(std::move(callback)),
        sorter_(sorter),
        partition_(std::move(partition)),
        start_time_(start_time) {}
  SortContext(const SortContext&) = delete;
  SortContext& operator=(const SortContext&) = delete;

  ~SortContext() = default;

  void ConnectWithInfo(DestinationInfo info) {
    // TODO(crbug.com/515502437): Pass in a net log.
    info.socket = sorter_->socket_factory_->CreateDatagramClientSocket(
        DatagramSocket::DEFAULT_BIND, target_network_, /*net_log=*/nullptr,
        NetLogSource());
    IPEndPoint dest = info.endpoint;
    // Even though no packets are sent, cannot use port 0 in Connect.
    if (dest.port() == 0) {
      dest = IPEndPoint(dest.address(), /*port=*/80);
    }
    sort_list_.push_back(std::move(info));
    size_t info_index = sort_list_.size() - 1;
    // This use of base::Unretained() is safe because the socket is owned by
    // SortContext, and the callback won't be called after the socket is
    // destroyed.
    int rv = sort_list_.back().socket->ConnectAsync(
        dest,
        base::BindOnce(&AddressSorterPosix::SortContext::RecordConnectResult,
                       base::Unretained(this), dest, info_index));
    progress_->record_socket_call();
    if (rv != ERR_IO_PENDING) {
      RecordConnectResultWithInfo(dest, rv, sort_list_.back());
    }
  }

  void UseCacheResultWithInfo(DestinationInfo info,
                              const ConnectPredictor::ConnectResult& result) {
    if (result.rv == OK) {
      info.source_address = result.source_address;
    } else {
      info.failed = true;
    }
    sort_list_.push_back(std::move(info));
    DestinationInfo& moved_info = sort_list_.back();
    RecordConnectResultWithInfo(moved_info.endpoint, result.rv, moved_info);
  }

 private:
  void RecordConnectResult(IPEndPoint dest, size_t info_index, int rv) {
    DestinationInfo& info = sort_list_[info_index];
    RecordConnectResultWithInfo(dest, rv, info);
  }

  void RecordConnectResultWithInfo(IPEndPoint dest,
                                   int rv,
                                   DestinationInfo& info) {
    const bool ready = progress_->complete_probe();
    if (rv == OK) {
      if (!info.source_address.has_value()) {
        IPEndPoint src;
        CHECK(info.socket);
        rv = info.socket->GetLocalAddress(&src);
        if (rv == OK) {
          info.source_address = src.address();
        } else {
          DLOG(WARNING) << "Could not get local address for "
                        << info.endpoint.ToStringWithoutPort() << " reason "
                        << rv;
          info.failed = true;
        }
      }
    } else {
      DVLOG(1) << "Could not connect to " << dest.ToStringWithoutPort()
               << " reason " << rv;
      info.failed = true;
    }

    if (partition_) {
      partition_->RecordResult(
          info.endpoint.address(),
          ConnectPredictor::ConnectResult{
              rv, info.source_address.value_or(IPAddress())});
    }

    if (ready) {
      FinishSort();
    }
  }

  void FinishSort() {
    base::UmaHistogramCounts100("Net.DNS.AddressSorterPosix.ConnectCalls",
                                progress_->socket_calls());

    for (auto& info : sort_list_) {
      if (info.failed) {
        continue;
      }

      CHECK(info.source_address.has_value());
      IPAddress src_address = info.source_address.value();

      auto iter = sorter_->source_map_.find(src_address);
      if (iter == sorter_->source_map_.end()) {
        //  |src_address| may not be in the map if |source_info_| has not been
        //  updated from the OS yet. It will be updated and HostCache cleared
        //  soon, but we still want to sort, so fill in an empty
        info.src = AddressSorterPosix::SourceAddressInfo();
      } else {
        info.src = iter->second;
      }

      if (info.src.scope == AddressSorterPosix::SCOPE_UNDEFINED) {
        sorter_->FillPolicy(src_address, &info.src);
      }

      info.common_prefix_length = dns_address_order::common_prefix(
          base::SpanToRustSlice(info.endpoint.address().bytes().span()),
          base::SpanToRustSlice(src_address.bytes().span()),
          info.src.prefix_length);
    }
    std::erase_if(sort_list_, [](auto& element) { return element.failed; });
    // Keep the existing stable sort for cross-family ties. Rule 9 applies
    // only when the two candidates belong to the same address family.
    std::stable_sort(sort_list_.begin(), sort_list_.end(),
                     [](const DestinationInfo& a, const DestinationInfo& b) {
                       return dns_address_order::precedes(Rank(a), Rank(b));
                     });

    std::vector<IPEndPoint> sorted_result = base::ToVector(
        sort_list_, [](const DestinationInfo& info) { return info.endpoint; });

    const base::TimeDelta elapsed = base::TimeTicks::Now() - start_time_;
    base::UmaHistogramCustomMicrosecondsTimes(
        "Net.DNS.AddressSorterPosix.SortDuration", elapsed,
        base::Microseconds(1), base::Seconds(1), 50);

    CallbackType callback = std::move(callback_);
    sorter_->FinishedSort(this);  // deletes this
    std::move(callback).Run(true, std::move(sorted_result));
  }

  rust::Box<dns_address_order::ProbeBatch> progress_;
  std::vector<DestinationInfo> sort_list_;
  NetworkAnonymizationKey anonymization_key_;
  handles::NetworkHandle target_network_ = handles::kInvalidNetworkHandle;
  AddressSorter::CallbackType callback_;

  raw_ptr<const AddressSorterPosix> sorter_;
  base::WeakPtr<ConnectPredictor::Partition> partition_;
  const base::TimeTicks start_time_;
};

AddressSorterPosix::AddressSorterPosix(ClientSocketFactory* socket_factory)
    : socket_factory_(socket_factory),
      connect_predictor_(ConnectPredictor::Create()) {
  NetworkChangeNotifier::AddIPAddressObserver(this);
  OnIPAddressChanged(NetworkChangeNotifier::IP_ADDRESS_CHANGE_NORMAL);
}

AddressSorterPosix::~AddressSorterPosix() {
  DCHECK_CALLED_ON_VALID_THREAD(thread_checker_);
  NetworkChangeNotifier::RemoveIPAddressObserver(this);
}

void AddressSorterPosix::Sort(const std::vector<IPEndPoint>& endpoints,
                              const NetworkAnonymizationKey& anonymization_key,
                              handles::NetworkHandle target_network,
                              CallbackType callback) const {
  DCHECK_CALLED_ON_VALID_THREAD(thread_checker_);

  auto partition =
      GetPartition(connect_predictor_.get(), target_network, anonymization_key);
  // Calling base::TimeTicks::Now() before std::make_unique<>() permits us to
  // include the memory allocation overhead in the time measurement.
  auto [it, inserted] = sort_contexts_.insert(std::make_unique<SortContext>(
      endpoints.size(), anonymization_key, target_network, std::move(callback),
      this, partition, base::TimeTicks::Now()));
  CHECK(inserted);
  auto* sort_context = it->get();
  for (const IPEndPoint& endpoint : endpoints) {
    DestinationInfo info;
    info.endpoint = endpoint;
    const auto policy = PolicyFor(info.endpoint.address());
    info.scope = static_cast<AddressScope>(policy.scope);
    info.precedence = policy.precedence;
    info.label = policy.label;

    if (partition) {
      if (auto maybe_connect_result =
              partition->Predict(info.endpoint.address())) {
        sort_context->UseCacheResultWithInfo(std::move(info),
                                             *maybe_connect_result);
        continue;
      }
    }

    sort_context->ConnectWithInfo(std::move(info));
  }
}

void AddressSorterPosix::OnIPAddressChanged(
    NetworkChangeNotifier::IPAddressChangeType change_type) {
  DCHECK_CALLED_ON_VALID_THREAD(thread_checker_);
  source_map_.clear();
#if BUILDFLAG(IS_LINUX)
  // TODO(crbug.com/40263501): This always returns nullptr on ChromeOS.
  const AddressMapOwnerLinux* address_map_owner =
      NetworkChangeNotifier::GetAddressMapOwner();
  if (!address_map_owner) {
    return;
  }
  AddressMapOwnerLinux::AddressMap map = address_map_owner->GetAddressMap();
  for (const auto& [address, msg] : map) {
    SourceAddressInfo& info = source_map_[address];
    info.native = false;  // TODO(szym): obtain this via netlink.
    info.deprecated = msg.ifa_flags & IFA_F_DEPRECATED;
    info.home = msg.ifa_flags & IFA_F_HOMEADDRESS;
    info.prefix_length = msg.ifa_prefixlen;
    FillPolicy(address, &info);
  }
#elif BUILDFLAG(IS_APPLE) || BUILDFLAG(IS_BSD)
  // It's not clear we will receive notification when deprecated flag changes.
  // Socket for ioctl.
  int ioctl_socket = socket(AF_INET6, SOCK_DGRAM, 0);
  if (ioctl_socket < 0)
    return;

  struct ifaddrs* addrs;
  int rv = getifaddrs(&addrs);
  if (rv < 0) {
    LOG(WARNING) << "getifaddrs failed " << rv;
    close(ioctl_socket);
    return;
  }

  for (struct ifaddrs* ifa = addrs; ifa != nullptr; ifa = ifa->ifa_next) {
    IPEndPoint src;
    if (!src.FromSockAddr(ifa->ifa_addr, ifa->ifa_addr->sa_len))
      continue;
    SourceAddressInfo& info = source_map_[src.address()];
    // Note: no known way to fill in |native| and |home|.
    info.native = info.home = info.deprecated = false;
    if (ifa->ifa_addr->sa_family == AF_INET6) {
      struct in6_ifreq ifr = {};
      UNSAFE_TODO(
          strncpy(ifr.ifr_name, ifa->ifa_name, sizeof(ifr.ifr_name) - 1));
      DCHECK_LE(ifa->ifa_addr->sa_len, sizeof(ifr.ifr_ifru.ifru_addr));
      UNSAFE_TODO(memcpy(&ifr.ifr_ifru.ifru_addr, ifa->ifa_addr,
                         ifa->ifa_addr->sa_len));
      rv = ioctl(ioctl_socket, SIOCGIFAFLAG_IN6, &ifr);
      if (rv >= 0) {
        info.deprecated = ifr.ifr_ifru.ifru_flags & IN6_IFF_DEPRECATED;
      } else {
        LOG(WARNING) << "SIOCGIFAFLAG_IN6 failed " << rv;
      }
    }
    if (ifa->ifa_netmask) {
      IPEndPoint netmask;
      if (netmask.FromSockAddr(ifa->ifa_netmask, ifa->ifa_addr->sa_len)) {
        info.prefix_length = MaskPrefixLength(netmask.address());
      } else {
        LOG(WARNING) << "FromSockAddr failed on netmask";
      }
    }
    FillPolicy(src.address(), &info);
  }
  freeifaddrs(addrs);
  close(ioctl_socket);
#endif
}

void AddressSorterPosix::FillPolicy(const IPAddress& address,
                                    SourceAddressInfo* info) const {
  DCHECK_CALLED_ON_VALID_THREAD(thread_checker_);
  const auto policy = PolicyFor(address);
  info->scope = static_cast<AddressScope>(policy.scope);
  info->label = policy.label;
}

void AddressSorterPosix::FinishedSort(SortContext* sort_context) const {
  auto it = sort_contexts_.find(sort_context);
  sort_contexts_.erase(it);
}

// static
std::unique_ptr<AddressSorter> AddressSorter::CreateAddressSorter() {
  return std::make_unique<AddressSorterPosix>(
      ClientSocketFactory::GetDefaultFactory());
}

}  // namespace net
