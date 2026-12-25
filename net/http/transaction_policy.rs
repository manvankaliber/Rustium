// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Retry and response policy for the HTTP network transaction.
//! Native code owns streams, credentials, callbacks and service lookups.

#[cxx::bridge(namespace = "net::transaction_policy")]
mod ffi {
    // Values match net_error_list.h and are checked by the native adapter.
    #[repr(i32)]
    enum NetError {
        Ok = 0,
        SocketNotConnected = -15,
        ConnectionClosed = -100,
        ConnectionReset = -101,
        ConnectionAborted = -103,
        ClientAuthCertNeeded = -110,
        ClientAuthSignatureFailed = -141,
        EarlyDataRejected = -178,
        WrongVersionOnEarlyData = -179,
        EmptyResponse = -324,
        Http2ServerRefusedStream = -351,
        Http2PingFailed = -352,
        QuicProtocolError = -356,
        QuicHandshakeFailed = -358,
        Http11Required = -365,
        ProxyHttp11Required = -366,
        QuicGoawayRequestCanBeRetried = -381,
    }

    #[repr(i32)]
    enum HttpStatus {
        EarlyHints = 103,
        RequestTimeout = 408,
        MisdirectedRequest = 421,
        TooEarly = 425,
    }

    #[repr(i32)]
    enum ResponseProtocol {
        Http1 = 0,
        Http2 = 1,
        Quic = 2,
        Other = 3,
    }

    // These values are persisted to logs. Entries 13, 14 and 15 were removed.
    #[repr(u8)]
    enum RetryReason {
        HttpRequestTimeout = 0,
        HttpMisdirectedRequest = 1,
        Http11Required = 2,
        SslClientAuthSignatureFailed = 3,
        ConnectionReset = 4,
        ConnectionClosed = 5,
        ConnectionAborted = 6,
        SocketNotConnected = 7,
        EmptyResponse = 8,
        EarlyDataRejected = 9,
        WrongVersionOnEarlyData = 10,
        Http2PingFailed = 11,
        Http2ServerRefusedStream = 12,
        QuicHandshakeFailed = 16,
        QuicGoawayRequestCanBeRetried = 17,
        QuicProtocolError = 18,
        Count = 19,
    }

    enum IoAction {
        ReturnError,
        CheckReusedConnection,
        RetryWithoutEarlyData,
        RetryProtocol,
        FindAlternativeService,
    }

    struct IoRetry {
        action: IoAction,
        reason: RetryReason,
    }

    enum ConnectionAction {
        ReturnError,
        TooManyRetries,
        Retry,
        RetryAndRecordInitialError,
    }

    enum RetrySchedule {
        Immediate,
        Yield,
        FirstYield,
    }

    enum AlternativeServiceAction {
        ReturnError,
        Retry,
        RetryWithoutAlternativeServices,
    }

    enum AuthBodyAction {
        Reconnect,
        Drain,
        Reuse,
    }

    enum HeaderReadAction {
        Continue,
        CloseForClientAuth,
        RetryHttp11,
    }

    struct HeaderRead {
        action: HeaderReadAction,
        result: NetError,
    }

    enum InitialHeaderAction {
        Continue,
        EarlyHints,
        RejectEarlyHints,
        CheckReusedConnectionForTimeout,
    }

    enum ResponseAction {
        Continue,
        RejectHttp09Put,
        CheckEarlyDataAcceptance,
        SkipInformational,
        CheckUploadForMisdirectedRetry,
    }

    // These values are persisted to logs.
    enum WebSocketFallbackResult {
        SuccessHttp11 = 0,
        SuccessHttp2 = 1,
        SuccessHttp11AfterFallback = 2,
        Failure = 3,
        FailureAfterFallback = 4,
        SuccessHttp3 = 5,
        Count = 6,
    }

    extern "Rust" {
        fn plan_io_retry(
            error: NetError,
            protocol_retries: usize,
            received_response: bool,
        ) -> IoRetry;
        fn plan_connection_retry(
            connection_reused: bool,
            received_response: bool,
            connection_retries: usize,
        ) -> ConnectionAction;
        fn max_connection_retries() -> i32;
        fn connection_retry_schedule(
            connection_retries: usize,
            async_enabled: bool,
        ) -> RetrySchedule;
        fn plan_alternative_service_retry(
            alternative_service_broken: bool,
            allow_retry_without_alternative_services: bool,
        ) -> AlternativeServiceAction;
        fn should_mark_retried_alternative_service_broken(
            alternative_services_enabled: bool,
            has_retried_alternative_service: bool,
        ) -> bool;
        fn retry_client_auth_signature(
            error: NetError,
            cleared_cached_certificate: bool,
            is_server: bool,
            configured_client_certificate: bool,
            protocol_retries: usize,
        ) -> bool;
        fn admit_restart(restarts: &mut usize) -> bool;
        fn plan_auth_body(connection_reusable: bool, body_complete: bool) -> AuthBodyAction;
        fn plan_auth_drain(result: i32, body_complete: bool) -> AuthBodyAction;
        fn requires_http11(error: NetError) -> bool;
        fn plan_header_read(result: NetError, has_headers: bool) -> HeaderRead;
        fn plan_initial_headers(
            status: HttpStatus,
            is_websocket: bool,
            protocol: ResponseProtocol,
        ) -> InitialHeaderAction;
        fn plan_response(
            status: HttpStatus,
            http09_put: bool,
            is_websocket: bool,
            can_send_early_data: bool,
            ip_pooling_enabled: bool,
            alternative_services_enabled: bool,
        ) -> ResponseAction;
        fn websocket_fallback_result(
            result: NetError,
            required_http11: bool,
            protocol: ResponseProtocol,
        ) -> WebSocketFallbackResult;
    }
}

use ffi::{
    AlternativeServiceAction, AuthBodyAction, ConnectionAction, HeaderRead, HeaderReadAction,
    HttpStatus, InitialHeaderAction, IoAction, IoRetry, NetError, ResponseAction, ResponseProtocol,
    RetryReason, RetrySchedule, WebSocketFallbackResult,
};

const MAX_PROTOCOL_RETRIES: usize = 2;
const MAX_CONNECTION_RETRIES: usize = 50;
const ASYNC_CONNECTION_RETRY_THRESHOLD: usize = MAX_CONNECTION_RETRIES / 2;
// Auth prompts and automatically supplied credentials share this restart limit.
const MAX_RESTARTS: usize = 32;

fn plan_io_retry(error: NetError, protocol_retries: usize, received_response: bool) -> IoRetry {
    use IoAction as Action;

    let (reason, action) = match error {
        // A pooled socket can close as it is being reused. This includes
        // preconnected sockets that fail before the first response.
        NetError::ConnectionReset => (RetryReason::ConnectionReset, Action::CheckReusedConnection),
        NetError::ConnectionClosed => {
            (RetryReason::ConnectionClosed, Action::CheckReusedConnection)
        }
        NetError::ConnectionAborted => {
            (RetryReason::ConnectionAborted, Action::CheckReusedConnection)
        }
        NetError::SocketNotConnected => {
            (RetryReason::SocketNotConnected, Action::CheckReusedConnection)
        }
        NetError::EmptyResponse => (RetryReason::EmptyResponse, Action::CheckReusedConnection),
        NetError::EarlyDataRejected => {
            (RetryReason::EarlyDataRejected, Action::RetryWithoutEarlyData)
        }
        NetError::WrongVersionOnEarlyData => {
            (RetryReason::WrongVersionOnEarlyData, Action::RetryWithoutEarlyData)
        }
        NetError::Http2PingFailed => (RetryReason::Http2PingFailed, Action::RetryProtocol),
        NetError::Http2ServerRefusedStream => {
            (RetryReason::Http2ServerRefusedStream, Action::RetryProtocol)
        }
        NetError::QuicHandshakeFailed => (RetryReason::QuicHandshakeFailed, Action::RetryProtocol),
        NetError::QuicGoawayRequestCanBeRetried => {
            (RetryReason::QuicGoawayRequestCanBeRetried, Action::RetryProtocol)
        }
        NetError::QuicProtocolError => {
            (RetryReason::QuicProtocolError, Action::FindAlternativeService)
        }
        _ => (RetryReason::Count, Action::ReturnError),
    };

    let action = match action {
        Action::RetryProtocol | Action::FindAlternativeService
            if protocol_retries >= MAX_PROTOCOL_RETRIES =>
        {
            Action::ReturnError
        }
        // Informational responses also prohibit QUIC protocol-error fallback.
        Action::FindAlternativeService if received_response => Action::ReturnError,
        _ => action,
    };
    IoRetry { action, reason }
}

fn plan_connection_retry(
    connection_reused: bool,
    received_response: bool,
    connection_retries: usize,
) -> ConnectionAction {
    if !connection_reused || received_response {
        return ConnectionAction::ReturnError;
    }
    if connection_retries >= MAX_CONNECTION_RETRIES {
        return ConnectionAction::TooManyRetries;
    }
    if connection_retries == 0 {
        return ConnectionAction::RetryAndRecordInitialError;
    }
    ConnectionAction::Retry
}

fn max_connection_retries() -> i32 {
    MAX_CONNECTION_RETRIES as i32
}

fn connection_retry_schedule(connection_retries: usize, async_enabled: bool) -> RetrySchedule {
    if !async_enabled || connection_retries < ASYNC_CONNECTION_RETRY_THRESHOLD {
        RetrySchedule::Immediate
    } else if connection_retries == ASYNC_CONNECTION_RETRY_THRESHOLD {
        RetrySchedule::FirstYield
    } else {
        RetrySchedule::Yield
    }
}

fn plan_alternative_service_retry(
    alternative_service_broken: bool,
    allow_retry_without_alternative_services: bool,
) -> AlternativeServiceAction {
    if alternative_service_broken {
        // A service marked broken during the request is skipped on retry.
        AlternativeServiceAction::Retry
    } else if allow_retry_without_alternative_services {
        AlternativeServiceAction::RetryWithoutAlternativeServices
    } else {
        AlternativeServiceAction::ReturnError
    }
}

fn should_mark_retried_alternative_service_broken(
    alternative_services_enabled: bool,
    has_retried_alternative_service: bool,
) -> bool {
    !alternative_services_enabled && has_retried_alternative_service
}

fn retry_client_auth_signature(
    error: NetError,
    cleared_cached_certificate: bool,
    is_server: bool,
    configured_client_certificate: bool,
    protocol_retries: usize,
) -> bool {
    cleared_cached_certificate
        && is_server
        && error == NetError::ClientAuthSignatureFailed
        && !configured_client_certificate
        && protocol_retries < MAX_PROTOCOL_RETRIES
}

fn admit_restart(restarts: &mut usize) -> bool {
    *restarts = (*restarts).wrapping_add(1);
    *restarts < MAX_RESTARTS
}

fn plan_auth_body(connection_reusable: bool, body_complete: bool) -> AuthBodyAction {
    if !connection_reusable {
        AuthBodyAction::Reconnect
    } else if !body_complete {
        AuthBodyAction::Drain
    } else {
        AuthBodyAction::Reuse
    }
}

fn plan_auth_drain(result: i32, body_complete: bool) -> AuthBodyAction {
    if result < 0 {
        AuthBodyAction::Reconnect
    } else if body_complete {
        AuthBodyAction::Reuse
    } else {
        AuthBodyAction::Drain
    }
}

fn requires_http11(error: NetError) -> bool {
    matches!(error, NetError::Http11Required | NetError::ProxyHttp11Required)
}

fn plan_header_read(result: NetError, has_headers: bool) -> HeaderRead {
    let action = if result == NetError::ClientAuthCertNeeded {
        HeaderReadAction::CloseForClientAuth
    } else if requires_http11(result) {
        HeaderReadAction::RetryHttp11
    } else {
        HeaderReadAction::Continue
    };

    // If the peer closed after sending partial headers, use those headers.
    let result =
        if result == NetError::ConnectionClosed && has_headers { NetError::Ok } else { result };
    HeaderRead { action, result }
}

fn plan_initial_headers(
    status: HttpStatus,
    is_websocket: bool,
    protocol: ResponseProtocol,
) -> InitialHeaderAction {
    if status == HttpStatus::EarlyHints {
        return if is_websocket {
            InitialHeaderAction::RejectEarlyHints
        } else {
            InitialHeaderAction::EarlyHints
        };
    }
    // A 408 can indicate a stale HTTP/1 socket. Multiplexed protocols do not
    // need this retry.
    if status == HttpStatus::RequestTimeout && protocol == ResponseProtocol::Http1 {
        return InitialHeaderAction::CheckReusedConnectionForTimeout;
    }
    InitialHeaderAction::Continue
}

fn plan_response(
    status: HttpStatus,
    http09_put: bool,
    is_websocket: bool,
    can_send_early_data: bool,
    ip_pooling_enabled: bool,
    alternative_services_enabled: bool,
) -> ResponseAction {
    if http09_put {
        return ResponseAction::RejectHttp09Put;
    }
    if status == HttpStatus::TooEarly && can_send_early_data {
        return ResponseAction::CheckEarlyDataAcceptance;
    }
    // 103 has already been processed. A WebSocket handshake can use 101.
    if status.repr / 100 == 1 && !is_websocket {
        return ResponseAction::SkipInformational;
    }
    if status == HttpStatus::MisdirectedRequest
        && (ip_pooling_enabled || alternative_services_enabled)
    {
        return ResponseAction::CheckUploadForMisdirectedRetry;
    }
    ResponseAction::Continue
}

fn websocket_fallback_result(
    result: NetError,
    required_http11: bool,
    protocol: ResponseProtocol,
) -> WebSocketFallbackResult {
    use WebSocketFallbackResult as Outcome;

    match (result, protocol, required_http11) {
        (_, ResponseProtocol::Other, _) => Outcome::Count,
        (NetError::Ok, ResponseProtocol::Http2, _) => Outcome::SuccessHttp2,
        (NetError::Ok, ResponseProtocol::Quic, _) => Outcome::SuccessHttp3,
        (NetError::Ok, _, true) => Outcome::SuccessHttp11AfterFallback,
        (NetError::Ok, _, false) => Outcome::SuccessHttp11,
        (_, _, true) => Outcome::FailureAfterFallback,
        (_, _, false) => Outcome::Failure,
    }
}
