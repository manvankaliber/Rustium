// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::request_http_job")]
mod ffi {
    enum HstsRequestAction {
        Proceed,
        BypassWithoutCredentials,
        Redirect,
    }

    // Correspond to net::PrivacyMode and NetworkDelegate::PrivacySetting.
    // The C++ adapter checks the values at compile time.
    enum CookiePrivacy {
        Allowed = 0,
        Blocked = 1,
        BlockedWithoutClientCerts = 2,
        PartitionedOnly = 3,
    }

    enum DelegatePrivacy {
        Allowed = 0,
        Blocked = 1,
        PartitionedOnly = 2,
    }

    enum TransactionAdmission {
        Start,
        MissingWebSocketHelper,
        UnsupportedMethod,
    }

    struct CookieContext {
        main_frame_navigation: bool,
        ignore_same_site: bool,
    }

    struct SetCookieDecision {
        exclude_user_preferences: bool,
        exclude_failure_to_store: bool,
        store: bool,
    }

    struct StartErrors {
        ok: i32,
        client_certificate_needed: i32,
        local_network_permission_missing: i32,
        dns_https_only: i32,
        certificate_interception_blocked: i32,
    }

    enum StartAction {
        ProcessHeaders,
        CertificateError,
        RequestClientCertificate,
        RequestLocalNetworkPermission,
        SynthesizeSecureRedirect,
        Error,
    }

    struct StartDisposition {
        action: StartAction,
        enforce_fatal_certificate_error: bool,
    }

    enum DecodingAction {
        Reject,
        CheckDictionaryUse,
        DecodeInJob,
    }

    enum AuthTarget {
        None,
        Proxy,
        Server,
    }

    enum ReadAction {
        Continue,
        Wait,
        Finish,
    }

    struct ReadErrors {
        pending: i32,
        content_length_mismatch: i32,
        incomplete_chunked_encoding: i32,
    }

    struct ReadDisposition {
        action: ReadAction,
        check_content_length: bool,
    }

    extern "Rust" {
        fn hsts_request_action(
            secure: bool,
            load_flags: i32,
            bypass_flag: i32,
            upgrade_required: bool,
        ) -> HstsRequestAction;
        fn privacy_without_credentials(send_client_certs: bool) -> CookiePrivacy;
        fn delegate_cookie_privacy(setting: DelegatePrivacy) -> CookiePrivacy;
        fn blocks_all_cookies(privacy: CookiePrivacy) -> bool;
        fn transaction_admission(
            is_websocket: bool,
            has_handshake_helper: bool,
            method: &[u8],
        ) -> TransactionAdmission;
        fn may_read_cookies(has_store: bool, credentials_allowed: bool) -> bool;
        fn may_save_cookies(has_store: bool, load_flags: i32, do_not_save_flag: i32) -> bool;
        fn cookie_context(
            network_ignores_same_site: bool,
            store_ignores_same_site: bool,
            main_frame: bool,
            force_main_frame: bool,
        ) -> CookieContext;
        fn clears_cookies(clear_site_data_token: &[u8]) -> bool;
        fn set_cookie_decision(
            included_after_delegate: bool,
            delegate_allows_cookie: bool,
            clearing_cookies: bool,
        ) -> SetCookieDecision;
        fn finish_cookie_operation(remaining: &mut i32) -> bool;
        fn can_process_secure_response_headers(valid_ssl: bool, cert_error: bool) -> bool;
        fn start_disposition(
            result: i32,
            cert_error: bool,
            errors: StartErrors,
        ) -> StartDisposition;
        fn decoding_action(encoding_count: usize, client_side_enabled: bool) -> DecodingAction;
        fn copy_fragment(preserve_fragment_for_target: bool) -> bool;
        fn allow_redirect_without_factory(caller_filters: bool, valid_http_target: bool) -> bool;
        fn auth_target(
            response_code: i32,
            proxy_canceled: bool,
            server_canceled: bool,
        ) -> AuthTarget;
        fn retry_with_storage_access(
            has_store: bool,
            credentials_allowed: bool,
            storage_access_inactive: bool,
            grant_eligible: bool,
            grant_eligible_via_header: bool,
        ) -> bool;
        fn ignore_body_length_error(has_length: bool, length: u64, decoded_bytes: u64) -> bool;
        fn read_disposition(
            result: i32,
            from_callback: bool,
            errors: ReadErrors,
        ) -> ReadDisposition;
    }
}

use ffi::{
    AuthTarget, CookieContext, CookiePrivacy, DecodingAction, DelegatePrivacy, HstsRequestAction,
    ReadAction, ReadDisposition, ReadErrors, SetCookieDecision, StartAction, StartDisposition,
    StartErrors, TransactionAdmission,
};

fn hsts_request_action(
    secure: bool,
    load_flags: i32,
    bypass_flag: i32,
    upgrade_required: bool,
) -> HstsRequestAction {
    if secure {
        HstsRequestAction::Proceed
    } else if load_flags & bypass_flag == bypass_flag {
        HstsRequestAction::BypassWithoutCredentials
    } else if upgrade_required {
        HstsRequestAction::Redirect
    } else {
        HstsRequestAction::Proceed
    }
}

fn privacy_without_credentials(send_client_certs: bool) -> CookiePrivacy {
    if send_client_certs {
        CookiePrivacy::Blocked
    } else {
        CookiePrivacy::BlockedWithoutClientCerts
    }
}

fn delegate_cookie_privacy(setting: DelegatePrivacy) -> CookiePrivacy {
    match setting {
        DelegatePrivacy::Allowed => CookiePrivacy::Allowed,
        DelegatePrivacy::PartitionedOnly => CookiePrivacy::PartitionedOnly,
        DelegatePrivacy::Blocked => CookiePrivacy::Blocked,
        _ => unreachable!("invalid NetworkDelegate privacy setting"),
    }
}

fn blocks_all_cookies(privacy: CookiePrivacy) -> bool {
    matches!(privacy, CookiePrivacy::Blocked | CookiePrivacy::BlockedWithoutClientCerts)
}

fn transaction_admission(
    is_websocket: bool,
    has_handshake_helper: bool,
    method: &[u8],
) -> TransactionAdmission {
    if is_websocket && !has_handshake_helper {
        TransactionAdmission::MissingWebSocketHelper
    } else if method == b"CONNECT" {
        // CONNECT's authority-form target is incompatible with URLRequest.
        TransactionAdmission::UnsupportedMethod
    } else {
        TransactionAdmission::Start
    }
}

fn may_read_cookies(has_store: bool, credentials_allowed: bool) -> bool {
    // Privacy-mode exclusions are applied after reading for logging purposes.
    has_store && credentials_allowed
}

fn may_save_cookies(has_store: bool, load_flags: i32, do_not_save_flag: i32) -> bool {
    has_store && load_flags & do_not_save_flag == 0
}

fn cookie_context(
    network_ignores_same_site: bool,
    store_ignores_same_site: bool,
    main_frame: bool,
    force_main_frame: bool,
) -> CookieContext {
    CookieContext {
        main_frame_navigation: main_frame || force_main_frame,
        ignore_same_site: network_ignores_same_site || store_ignores_same_site,
    }
}

fn clears_cookies(clear_site_data_token: &[u8]) -> bool {
    matches!(clear_site_data_token, b"\"cookies\"" | b"\"*\"")
}

fn set_cookie_decision(
    included_after_delegate: bool,
    delegate_allows_cookie: bool,
    clearing_cookies: bool,
) -> SetCookieDecision {
    SetCookieDecision {
        // A veto can come without a corresponding exclusion from the delegate.
        exclude_user_preferences: included_after_delegate && !delegate_allows_cookie,
        exclude_failure_to_store: clearing_cookies,
        store: included_after_delegate && delegate_allows_cookie && !clearing_cookies,
    }
}

fn finish_cookie_operation(remaining: &mut i32) -> bool {
    *remaining -= 1;
    *remaining == 0
}

fn can_process_secure_response_headers(valid_ssl: bool, cert_error: bool) -> bool {
    valid_ssl && !cert_error
}

fn start_disposition(result: i32, cert_error: bool, errors: StartErrors) -> StartDisposition {
    let action = if result == errors.ok {
        StartAction::ProcessHeaders
    } else if cert_error {
        StartAction::CertificateError
    } else if result == errors.client_certificate_needed {
        StartAction::RequestClientCertificate
    } else if result == errors.local_network_permission_missing {
        StartAction::RequestLocalNetworkPermission
    } else if result == errors.dns_https_only {
        StartAction::SynthesizeSecureRedirect
    } else {
        StartAction::Error
    };
    StartDisposition {
        action,
        enforce_fatal_certificate_error: result != errors.certificate_interception_blocked,
    }
}

fn decoding_action(encoding_count: usize, client_side_enabled: bool) -> DecodingAction {
    const MAX_NESTED_SOURCE_STREAM_DEPTH: usize = 10;
    if encoding_count > MAX_NESTED_SOURCE_STREAM_DEPTH {
        DecodingAction::Reject
    } else if client_side_enabled {
        DecodingAction::CheckDictionaryUse
    } else {
        DecodingAction::DecodeInJob
    }
}

fn copy_fragment(preserve_fragment_for_target: bool) -> bool {
    !preserve_fragment_for_target
}

fn allow_redirect_without_factory(caller_filters: bool, valid_http_target: bool) -> bool {
    caller_filters || valid_http_target
}

fn auth_target(response_code: i32, proxy_canceled: bool, server_canceled: bool) -> AuthTarget {
    match response_code {
        407 if !proxy_canceled => AuthTarget::Proxy,
        401 if !server_canceled => AuthTarget::Server,
        _ => AuthTarget::None,
    }
}

fn retry_with_storage_access(
    has_store: bool,
    credentials_allowed: bool,
    storage_access_inactive: bool,
    grant_eligible: bool,
    grant_eligible_via_header: bool,
) -> bool {
    may_read_cookies(has_store, credentials_allowed)
        && storage_access_inactive
        && !grant_eligible
        && !grant_eligible_via_header
}

fn ignore_body_length_error(has_length: bool, length: u64, decoded_bytes: u64) -> bool {
    has_length && length == decoded_bytes
}

fn read_disposition(result: i32, from_callback: bool, errors: ReadErrors) -> ReadDisposition {
    let action = if !from_callback && result == errors.pending {
        ReadAction::Wait
    } else if result <= 0 {
        ReadAction::Finish
    } else {
        ReadAction::Continue
    };
    // Both eligible errors are terminal whether or not a length match turns
    // them into EOF. Their action therefore needs no recalculation afterward.
    ReadDisposition {
        action,
        check_content_length: result == errors.content_length_mismatch
            || result == errors.incomplete_chunked_encoding,
    }
}
