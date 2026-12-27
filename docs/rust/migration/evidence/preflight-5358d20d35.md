# Manual review of the 43 preflight notices

Reviewed Network revision `5358d20d3537083fa772a2ad09a5bb98b0b132e5` against
`f8f94d3f783f393df0d1da4813b49765ac4800dc`. Of the 112 original notices, 43 remained
when the original checker ran on this revision. This review covers those 43.

The source review found no invalid reference, duplicate definition or mismatched
signature among these notices. With the more conservative field check, strict
preflight on the same 632 files returned **0 errors and 9 review notices**
(exit 1). The nine marked **Review** stay visible because the checker cannot
resolve their receiver types. This document has no effect on scan results.
Generated headers were inspected in the existing output. No fresh native build
or runtime parity check was performed for this review.

## How to read the evidence

Locations in the second column reproduce the original diagnostics. File-level
findings use line 1. Short filenames refer to the same directory as the finding.

- The five probe targets select alternate roots under the default-toolchain
  component-build guard in `build/rust/rustium_reference_probe.gni:8-12`.
- The three platform test includes are reached through
  `net/base/net_error_rust_core.rs:13-19`. The test target lists their sources
  at `net/BUILD.gn:8840-8854`.
- DNS response imports come from `dns_response_rust_ffi.rs:4,184`.
  The core uses the bridge's own result and record types at
  `dns_response_rust_core.rs:7`. The table preserves argument order.
- Both DNS request implementations have a reference header with the
  `dns_resolution_original_` prefix. Neither access uses `DnsTCPAttempt`.
- The estimator inherits from `NetworkQualityEstimator` at
  `net/nqe/network_quality_estimator_test_util.h:31`.
  `network_quality_estimator_params.h:63` supplies `TypicalNetworkQuality`.
- The two TCP socket types are passed to `State` at
  `net/socket/tcp_client_socket_rust_test.cc:502-511`. Both grant the peer access
  in their headers at lines 148 and 146 respectively.

## Individual checks

| # | Original location | Evidence | Current scan |
|---|---|---|---|
| 1 | `net/base/net_error_rust_ffi_reference_probe.rs:1` | `net/BUILD.gn:8863` selects this probe as the alternate crate root for `net_error_rust`. | Clear |
| 2 | `net/base/net_error_rust_posix_tests.rs:1` | `net_error_rust_posix.rs:205` includes this test under `cfg(test)`. | Clear |
| 3 | `net/base/net_error_rust_win_native_tests.rs:1` | `net_error_rust_win_native.rs:211` includes this test under `cfg(test)`. The containing module also requires Windows. | Clear |
| 4 | `net/base/net_error_rust_win_tests.rs:1` | `net_error_rust_win.rs:213` includes this test under `cfg(test)`. | Clear |
| 5 | `net/buildflags.h:1` | `net/BUILD.gn:110-112` generates `gen/net/disk_cache/buildflags.h`. Verified `BUILDFLAG_INTERNAL_ENABLE_DISK_CACHE_SQL_BACKEND` in the output. | Clear |
| 6 | `net/cookies/cookie_family_ffi.rs:320` | The two `Native::check` implementations at 276 and 320 satisfy separate traits. Both `BaseProvider` (cookie_family_base.rs:70) and `Lists` (cookie_family_util.rs:544) require `(&mut self, u32, bool)`. | Clear |
| 7 | `net/cookies/cookie_family_ffi.rs:351` | The two `Native::len` implementations at 310 and 351 match `Lists` (cookie_family_util.rs:541) and `Keys` (cookie_family_collection.rs:13). Both take `&mut self` and `bool` and return `usize`. | Clear |
| 8 | `net/cronet_buildflags.h:1` | `net/BUILD.gn:104-106` generates `gen/net/base/cronet_buildflags.h`. Verified `BUILDFLAG_INTERNAL_CRONET_BUILD` in the output. | Clear |
| 9 | `net/dns/dns_host_cache_rust_ops.rs:1` | The FFI root at `dns_host_cache_rust_ffi.rs:3` loads the core. Its `include!` at `dns_host_cache_rust_core.rs:10` matches the input listed at `net/BUILD.gn:8457-8464`. | Clear |
| 10 | `net/dns/dns_resolution_family_attached_rust_unittest.cc:47` | The alias at 25 and construction at 44 select `RequestImpl`. The peer, `STATE_NONE` and `next_state_` are in `host_resolver_manager_request_impl.h:128,137,173` and its reference counterpart at 140,148,184. | **Review** |
| 11 | `net/dns/dns_resolution_family_attached_rust_unittest.cc:60` | The alias at 26 and construction at 57 select `ServiceEndpointRequestImpl`. The peer, `State::kNone` and `next_state_` are in `host_resolver_manager_service_endpoint_request_impl.h:91,94,119` and its reference counterpart at 102,104,129. | **Review** |
| 12 | `net/dns/dns_response_rust_ffi.rs:56` | Matched `init_parse(&[u8], &[u8], &[u8], u16, u16, bool) -> ParseResult` to the public definition at `dns_response_rust_core.rs:188`. | Clear |
| 13 | `net/dns/dns_response_rust_ffi.rs:64` | Matched `field_value(&[u8], usize) -> u16` to the public definition at `dns_response_rust_core.rs:181`. | Clear |
| 14 | `net/dns/dns_response_rust_ffi.rs:65` | Matched `valid_rcode(u8) -> bool` to the public definition at `dns_response_rust_core.rs:313`. | Clear |
| 15 | `net/dns/dns_response_rust_ffi.rs:66` | Matched `record_size(&[u8], u16, usize, usize) -> usize` to the public definition at `dns_response_rust_core.rs:246`. | Clear |
| 16 | `net/dns/dns_response_rust_ffi.rs:68` | Matched `build(u16, bool, u8, u16, u16, &[u8], bool, &[Record], usize, usize, bool, bool) -> BuildResult` to the public definition at `dns_response_rust_core.rs:320`. | Clear |
| 17 | `net/dns/dns_test_util.cc:580` | A comment ends in a period. The bare assignment at 581 uses `MockTransaction::result_`, declared at 698. | Clear |
| 18 | `net/grit/net_resources.h:1` | `net/BUILD.gn:3468-3472` generates `gen/net/grit/net_resources.h`. Verified `IDR_DIR_HEADER_HTML` in the output. | Clear |
| 19 | `net/http/auth_challenge_ffi_reference_probe.rs:1` | `net/BUILD.gn:6364` selects this probe as the alternate crate root for `auth_challenge_rust`. | Clear |
| 20 | `net/http/http_auth_cache_rust_ffi_reference_probe.rs:1` | `net/BUILD.gn:7955` selects this probe as the alternate crate root for `http_auth_cache_rust`. | Clear |
| 21 | `net/http/http_request_headers_rust_ffi_reference_probe.rs:1` | `net/BUILD.gn:7171` selects this probe as the alternate crate root for `http_request_headers_rust`. | Clear |
| 22 | `net/log/net_log_values_rust_ffi_reference_probe.rs:1` | `net/BUILD.gn:7089` selects this probe as the alternate crate root for `net_log_values_rust`. | Clear |
| 23 | `net/net_buildflags.h:1` | `net/BUILD.gn:66-67` generates `gen/net/net_buildflags.h`. Verified `BUILDFLAG_INTERNAL_DISABLE_FILE_SUPPORT` in the output. | Clear |
| 24 | `net/nqe/network_quality_estimator_unittest.cc:2183` | The estimator at 2131 inherits `params_` from `NetworkQualityEstimator` at `network_quality_estimator.h:408`. The test has friend access at 432 and reads `http_rtt()` via `TypicalNetworkQuality`. | **Review** |
| 25 | `net/nqe/network_quality_estimator_unittest.cc:2186` | The estimator at 2131 inherits `params_` from `NetworkQualityEstimator` at `network_quality_estimator.h:408`. The test has friend access at 432 and reads `transport_rtt()` via `TypicalNetworkQuality`. | **Review** |
| 26 | `net/nqe/network_quality_estimator_unittest.cc:2188` | The estimator at 2131 inherits `params_` from `NetworkQualityEstimator` at `network_quality_estimator.h:408`. The test has friend access at 432 and reads `downstream_throughput_kbps()` via `TypicalNetworkQuality`. | **Review** |
| 27 | `net/nqe/network_quality_estimator_unittest.cc:2236` | The estimator at 2223 inherits `params_` from `NetworkQualityEstimator` at `network_quality_estimator.h:408`. The test has friend access at 428 and reads `http_rtt()` via `TypicalNetworkQuality`. | **Review** |
| 28 | `net/nqe/network_quality_estimator_unittest.cc:2242` | The estimator at 2223 inherits `params_` from `NetworkQualityEstimator` at `network_quality_estimator.h:408`. The test has friend access at 428 and reads `transport_rtt()` via `TypicalNetworkQuality`. | **Review** |
| 29 | `net/quic/quic_chromium_client_session_test.cc:2952` | The period ends a comment. The unqualified assignment at 2953 uses `QuicChromiumClientSessionTest::default_network_` declared at 461. | Clear |
| 30 | `net/quic/quic_chromium_client_session_test.cc:2986` | The period ends a comment. The unqualified assignment at 2987 uses `QuicChromiumClientSessionTest::default_network_` declared at 461. | Clear |
| 31 | `net/quic/quic_chromium_client_session_test.cc:3011` | The period ends a comment. The unqualified assignment at 3012 uses `QuicChromiumClientSessionTest::default_network_` declared at 461. | Clear |
| 32 | `net/quic/quic_chromium_client_session_test.cc:3145` | The period ends a comment. The unqualified assignment at 3146 uses `QuicChromiumClientSessionTest::default_network_` declared at 461. | Clear |
| 33 | `net/quic/quic_chromium_client_session_test.cc:3178` | The period ends a comment. The unqualified assignment at 3179 uses `QuicChromiumClientSessionTest::default_network_` declared at 461. | Clear |
| 34 | `net/quic/quic_chromium_client_session_test.cc:3524` | The period ends a comment. The unqualified assignment at 3525 uses `QuicChromiumClientSessionTest::default_network_` declared at 461. | Clear |
| 35 | `net/quic/quic_chromium_client_session_test.cc:3556` | The period ends a comment. The unqualified assignment at 3557 uses `QuicChromiumClientSessionTest::default_network_` declared at 461. | Clear |
| 36 | `net/quic/quic_chromium_client_session_test.cc:3607` | The period ends a comment. The unqualified assignment at 3608 uses `QuicChromiumClientSessionTest::default_network_` declared at 461. | Clear |
| 37 | `net/quic/quic_session_pool_peer.cc:113` | The parameter at 98 is `QuicSessionPool* pool`. The peer has access at `quic_session_pool.h:636` and `active_sessions_` is declared at 961. | Clear |
| 38 | `net/quic/quic_session_pool_peer.cc:148` | The parameter at 147 is `QuicSessionPool* pool`. The peer has access at `quic_session_pool.h:636` and `yield_after_packets_` is declared at 1011. | Clear |
| 39 | `net/socket/socket_test_util.cc:1280` | The period ends a comment. At 1281 `MockTCPClientSocket::Connect` uses inherited `MockClientSocket::connected_`. See `socket_test_util.h:949,960`. | Clear |
| 40 | `net/socket/socket_test_util.cc:1594` | The period ends a comment. At 1595 `MockSSLClientSocket::ConfirmHandshake` assigns its own `in_confirm_handshake_` from `socket_test_util.h:1126`. | Clear |
| 41 | `net/socket/tcp_client_socket_rust_test_support.h:30` | The peer reads `previously_disconnected_` on both template instantiations. Verified the member at `tcp_client_socket.h:224` and `tcp_client_socket_rust_reference.h:232`. | **Review** |
| 42 | `net/socket/tcp_client_socket_rust_test_support.h:30` | The peer reads `was_ever_used_` on both template instantiations. Verified the member at `tcp_client_socket.h:231` and `tcp_client_socket_rust_reference.h:239`. | **Review** |
| 43 | `net/third_party/quiche/base/component_export.h:1` | The two proto targets at `net/third_party/quiche/BUILD.gn:107,879` use a root-relative `cc_include`. Verified `COMPONENT_EXPORT` at `base/component_export.h:18`. | Clear |
