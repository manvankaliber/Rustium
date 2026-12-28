// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::factory_job_policy")]
mod ffi {
    enum JobKind {
        Main = 0,
        Alternative = 1,
        DnsAlpnH3 = 2,
        Preconnect = 3,
        PreconnectDnsAlpnH3 = 4,
        WebSocketH3 = 5,
    }

    enum Http2Lookup {
        Keep,
        Watch,
        ProbeIpPool,
    }

    enum SocketAction {
        Preconnect,
        WebSocket,
        Http,
    }

    enum Negotiation {
        Keep,
        Quic,
        SocketAlpn,
    }

    enum PreconnectAction {
        ReturnResult,
        ReturnOk,
        CreateStream,
        NotifyFailure,
        Continue,
    }

    enum ConnectionAction {
        ReconsiderProxy,
        AlpnFailure,
        ReturnResult,
        CreateTcpStream,
        CreateQuicStream,
    }

    enum StreamAction {
        Preconnect,
        WebSocket,
        Bidirectional,
        Http,
        RejectWebSocket,
        RejectHttp1,
    }

    enum Completion {
        Preconnect,
        CertificateError,
        ClientAuth,
        WebSocket,
        Bidirectional,
        MissingBidirectional,
        Http,
        Failed,
    }

    extern "Rust" {
        fn use_quic(kind: JobKind, explicit_or_forced: bool) -> bool;
        fn require_dns_https_alpn(kind: JobKind) -> bool;
        fn is_preconnect(kind: JobKind) -> bool;
        fn get_to_https_proxy(https_get_proxy: bool, http_origin: bool) -> bool;
        fn allows_untunneled_proxy(quic: bool, ssl: bool, websocket: bool) -> bool;
        fn can_reuse_http2(
            websocket: bool,
            websocket_h2: bool,
            https: bool,
            https_get_proxy: bool,
        ) -> bool;
        fn http2_lookup(has_session: bool, watching: bool, ip_pooling: bool) -> Http2Lookup;
        fn socket_action(kind: JobKind, websocket: bool) -> SocketAction;
        fn negotiation(success: bool, quic: bool, ssl: bool) -> Negotiation;
        fn reject_fresh_http2(http2: bool, websocket: bool) -> bool;
        fn preconnect_action(
            quic: bool,
            propagate_errors: bool,
            has_http2_session: bool,
            success: bool,
            initialized: bool,
        ) -> PreconnectAction;
        fn connection_action(
            failed_quic_proxy: bool,
            missing_expected_http2: bool,
            failed: bool,
            ssl_started: bool,
            expect_http2: bool,
            quic: bool,
        ) -> ConnectionAction;
        fn multiplexed_stream_action(websocket: bool, bidirectional: bool) -> StreamAction;
        fn http2_stream_action(
            websocket: bool,
            websocket_h2: bool,
            bidirectional: bool,
        ) -> StreamAction;
        fn http1_stream_action(
            preconnect: bool,
            websocket: bool,
            http1_allowed: bool,
        ) -> StreamAction;
        fn completion(
            preconnect: bool,
            certificate_error: bool,
            client_auth: bool,
            success: bool,
            websocket: bool,
            bidirectional: bool,
            has_bidirectional_stream: bool,
        ) -> Completion;
    }
}

use ffi::{
    Completion, ConnectionAction, Http2Lookup, JobKind, Negotiation, PreconnectAction,
    SocketAction, StreamAction,
};

fn use_quic(kind: JobKind, explicit_or_forced: bool) -> bool {
    explicit_or_forced || require_dns_https_alpn(kind) || kind == JobKind::WebSocketH3
}

fn require_dns_https_alpn(kind: JobKind) -> bool {
    kind == JobKind::DnsAlpnH3 || kind == JobKind::PreconnectDnsAlpnH3
}

fn is_preconnect(kind: JobKind) -> bool {
    kind == JobKind::Preconnect || kind == JobKind::PreconnectDnsAlpnH3
}

fn get_to_https_proxy(https_get_proxy: bool, http_origin: bool) -> bool {
    https_get_proxy && http_origin
}

fn allows_untunneled_proxy(quic: bool, ssl: bool, websocket: bool) -> bool {
    !quic && !ssl && !websocket
}

fn can_reuse_http2(
    websocket: bool,
    websocket_h2: bool,
    https: bool,
    https_get_proxy: bool,
) -> bool {
    if websocket {
        websocket_h2
    } else {
        https || https_get_proxy
    }
}

fn http2_lookup(has_session: bool, watching: bool, ip_pooling: bool) -> Http2Lookup {
    if has_session {
        Http2Lookup::Keep
    } else if !watching {
        Http2Lookup::Watch
    } else if ip_pooling {
        Http2Lookup::ProbeIpPool
    } else {
        Http2Lookup::Keep
    }
}

fn socket_action(kind: JobKind, websocket: bool) -> SocketAction {
    // The DNS ALPN preconnect is handled on the QUIC path.
    if kind == JobKind::Preconnect {
        SocketAction::Preconnect
    } else if websocket {
        SocketAction::WebSocket
    } else {
        SocketAction::Http
    }
}

fn negotiation(success: bool, quic: bool, ssl: bool) -> Negotiation {
    match (success, quic, ssl) {
        (false, _, _) | (true, true, false) => Negotiation::Keep,
        (true, true, true) => Negotiation::Quic,
        (true, false, _) => Negotiation::SocketAlpn,
    }
}

fn reject_fresh_http2(http2: bool, websocket: bool) -> bool {
    http2 && websocket
}

fn preconnect_action(
    quic: bool,
    propagate_errors: bool,
    has_http2_session: bool,
    success: bool,
    initialized: bool,
) -> PreconnectAction {
    if quic {
        PreconnectAction::ReturnResult
    } else if !propagate_errors {
        PreconnectAction::ReturnOk
    } else if has_http2_session {
        PreconnectAction::CreateStream
    } else if !success || !initialized {
        PreconnectAction::NotifyFailure
    } else {
        PreconnectAction::Continue
    }
}

fn connection_action(
    failed_quic_proxy: bool,
    missing_expected_http2: bool,
    failed: bool,
    ssl_started: bool,
    expect_http2: bool,
    quic: bool,
) -> ConnectionAction {
    if failed_quic_proxy {
        // A QUIC proxy failure can trigger proxy fallback regardless of TLS.
        ConnectionAction::ReconsiderProxy
    } else if missing_expected_http2 {
        ConnectionAction::AlpnFailure
    } else if failed {
        // A failed alternative or QUIC job must preserve its error. A regular
        // TCP job can try another proxy only before the TLS handshake starts.
        if ssl_started || expect_http2 || quic {
            ConnectionAction::ReturnResult
        } else {
            ConnectionAction::ReconsiderProxy
        }
    } else if quic {
        ConnectionAction::CreateQuicStream
    } else {
        ConnectionAction::CreateTcpStream
    }
}

fn multiplexed_stream_action(websocket: bool, bidirectional: bool) -> StreamAction {
    if websocket {
        StreamAction::WebSocket
    } else if bidirectional {
        StreamAction::Bidirectional
    } else {
        StreamAction::Http
    }
}

fn http2_stream_action(websocket: bool, websocket_h2: bool, bidirectional: bool) -> StreamAction {
    if websocket && !websocket_h2 {
        StreamAction::RejectWebSocket
    } else {
        multiplexed_stream_action(websocket, bidirectional)
    }
}

fn http1_stream_action(preconnect: bool, websocket: bool, http1_allowed: bool) -> StreamAction {
    if preconnect {
        StreamAction::Preconnect
    } else if websocket {
        StreamAction::WebSocket
    } else if !http1_allowed {
        StreamAction::RejectHttp1
    } else {
        StreamAction::Http
    }
}

fn completion(
    preconnect: bool,
    certificate_error: bool,
    client_auth: bool,
    success: bool,
    websocket: bool,
    bidirectional: bool,
    has_bidirectional_stream: bool,
) -> Completion {
    if preconnect {
        Completion::Preconnect
    } else if certificate_error {
        Completion::CertificateError
    } else if client_auth {
        Completion::ClientAuth
    } else if !success {
        Completion::Failed
    } else if websocket {
        Completion::WebSocket
    } else if !bidirectional {
        Completion::Http
    } else if has_bidirectional_stream {
        Completion::Bidirectional
    } else {
        Completion::MissingBidirectional
    }
}
