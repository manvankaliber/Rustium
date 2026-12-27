// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[allow(dead_code)]
#[path = "../base/net_error_rust_ids.rs"]
mod errors;

mod dns_network_address_order;
mod dns_network_config;
mod dns_network_doh;
mod dns_network_endpoints;
mod dns_network_hosts;
mod dns_network_lookup;
mod dns_network_manager_job;
mod dns_network_mdns_cache;
mod dns_network_mdns_io;
mod dns_network_nat64;
mod dns_network_servers;
mod dns_network_stale;
mod dns_network_task;
mod dns_network_tcp;
mod dns_network_udp;
