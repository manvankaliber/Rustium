// Copyright 2020 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#include "net/dns/dns_server_iterator.h"

#include "net/dns/dns_network_servers.rs.h"
#include "net/dns/dns_session.h"
#include "net/dns/resolve_context.h"

namespace net {
DnsServerIterator::DnsServerIterator(size_t nameservers_size,
                                     size_t starting_index,
                                     int max_times_returned,
                                     int max_failures,
                                     const ResolveContext* resolve_context,
                                     const DnsSession* session)
    : attempts_(dns_server_state::new_attempts(nameservers_size,
                                               starting_index,
                                               max_times_returned,
                                               max_failures)),
      resolve_context_(resolve_context ? resolve_context->GetWeakPtr()
                                       : nullptr),
      session_(session ? session->GetWeakPtr() : nullptr) {
  CHECK(starting_index < nameservers_size || nameservers_size == 0);
}

DnsServerIterator::~DnsServerIterator() = default;

std::vector<dns_server_state::Server> DohDnsServerIterator::ObserveServers()
    const {
  std::vector<dns_server_state::Server> servers;
  servers.reserve(attempts_->server_count());
  for (size_t i = 0; i < attempts_->server_count(); ++i) {
    const bool eligible =
        secure_dns_mode_ == SecureDnsMode::kSecure ||
        resolve_context_->GetDohServerAvailability(i, session_.get());
    servers.push_back(
        resolve_context_->doh_server_stats_.at(i).health->observe(eligible));
  }
  return servers;
}

size_t DohDnsServerIterator::GetNextAttemptIndex() {
  CHECK(resolve_context_);
  CHECK(session_);
  DCHECK(resolve_context_->IsCurrentSession(session_.get()));
  const auto servers = ObserveServers();
  return attempts_->take({servers.data(), servers.size()});
}

bool DohDnsServerIterator::AttemptAvailable() {
  if (!resolve_context_ || !session_ ||
      !resolve_context_->IsCurrentSession(session_.get())) {
    return false;
  }
  const auto servers = ObserveServers();
  return attempts_->can_attempt({servers.data(), servers.size()});
}

std::vector<dns_server_state::Server> ClassicDnsServerIterator::ObserveServers()
    const {
  std::vector<dns_server_state::Server> servers;
  servers.reserve(attempts_->server_count());
  for (size_t i = 0; i < attempts_->server_count(); ++i) {
    servers.push_back(
        resolve_context_->classic_server_stats_.at(i).health->observe(true));
  }
  return servers;
}

size_t ClassicDnsServerIterator::GetNextAttemptIndex() {
  CHECK(resolve_context_);
  CHECK(session_);
  DCHECK(resolve_context_->IsCurrentSession(session_.get()));
  const auto servers = ObserveServers();
  return attempts_->take({servers.data(), servers.size()});
}

bool ClassicDnsServerIterator::AttemptAvailable() {
  if (!resolve_context_ || !session_ ||
      !resolve_context_->IsCurrentSession(session_.get())) {
    return false;
  }
  const auto servers = ObserveServers();
  return attempts_->can_attempt({servers.data(), servers.size()});
}

size_t PlatformDnsServerIterator::GetNextAttemptIndex() {
  const dns_server_state::Server server{true, 0, 0};
  return attempts_->take({&server, 1});
}

bool PlatformDnsServerIterator::AttemptAvailable() {
  const dns_server_state::Server server{true, 0, 0};
  return attempts_->can_attempt({&server, 1});
}

}  // namespace net
