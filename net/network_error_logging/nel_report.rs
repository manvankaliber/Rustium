// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[allow(dead_code)]
#[path = "../base/net_error_rust_ids.rs"]
mod ids;
use ids::*;

#[cxx::bridge(namespace = "net::nel_report")]
mod ffi {
    struct Report {
        phase: &'static str,
        kind: &'static str,
        discard: bool,
        clear_response: bool,
        success: bool,
    }

    extern "Rust" {
        fn plan_report(
            error: i32,
            status: i32,
            upload: bool,
            subdomain: bool,
            address_changed: bool,
        ) -> Report;
    }
}

const OK: i32 = 0;
const APPLICATION: &str = "application";
const CONNECTION: &str = "connection";
const DNS: &str = "dns";

fn phase_and_kind(error: i32) -> (&'static str, &'static str) {
    match error {
        OK => (APPLICATION, "ok"),
        ERR_NAME_NOT_RESOLVED => (DNS, "dns.name_not_resolved"),
        ERR_NAME_RESOLUTION_FAILED => (DNS, "dns.failed"),
        ERR_DNS_TIMED_OUT => (DNS, "dns.timed_out"),
        ERR_DNS_MALFORMED_RESPONSE => (DNS, "dns.protocol"),
        ERR_DNS_FORMAT_ERROR
        | ERR_DNS_SERVER_FAILURE
        | ERR_DNS_NOT_IMPLEMENTED
        | ERR_DNS_REFUSED
        | ERR_DNS_OTHER_FAILURE => (DNS, "dns.server"),
        ERR_TIMED_OUT | ERR_CONNECTION_TIMED_OUT => (CONNECTION, "tcp.timed_out"),
        ERR_CONNECTION_CLOSED => (CONNECTION, "tcp.closed"),
        ERR_CONNECTION_RESET => (CONNECTION, "tcp.reset"),
        ERR_CONNECTION_REFUSED => (CONNECTION, "tcp.refused"),
        ERR_CONNECTION_ABORTED => (CONNECTION, "tcp.aborted"),
        ERR_ADDRESS_INVALID => (CONNECTION, "tcp.address_invalid"),
        ERR_ADDRESS_UNREACHABLE => (CONNECTION, "tcp.address_unreachable"),
        ERR_CONNECTION_FAILED => (CONNECTION, "tcp.failed"),
        ERR_SSL_VERSION_OR_CIPHER_MISMATCH => (CONNECTION, "tls.version_or_cipher_mismatch"),
        ERR_BAD_SSL_CLIENT_AUTH_CERT => (CONNECTION, "tls.bad_client_auth_cert"),
        ERR_CERT_INVALID => (CONNECTION, "tls.cert.invalid"),
        ERR_CERT_COMMON_NAME_INVALID => (CONNECTION, "tls.cert.name_invalid"),
        ERR_CERT_DATE_INVALID => (CONNECTION, "tls.cert.date_invalid"),
        ERR_CERT_AUTHORITY_INVALID => (CONNECTION, "tls.cert.authority_invalid"),
        ERR_CERT_REVOKED => (CONNECTION, "tls.cert.revoked"),
        ERR_SSL_PINNED_KEY_NOT_IN_CERT_CHAIN => {
            (CONNECTION, "tls.cert.pinned_key_not_in_cert_chain")
        }
        ERR_SSL_PROTOCOL_ERROR => (CONNECTION, "tls.protocol.error"),
        ERR_INSECURE_RESPONSE => (CONNECTION, "tls.failed"),
        ERR_SSL_UNRECOGNIZED_NAME_ALERT => (CONNECTION, "tls.unrecognized_name_alert"),
        ERR_HTTP2_PING_FAILED => (APPLICATION, "h2.ping_failed"),
        ERR_HTTP2_PROTOCOL_ERROR => (CONNECTION, "h2.protocol.error"),
        ERR_QUIC_PROTOCOL_ERROR => (CONNECTION, "h3.protocol.error"),
        ERR_TOO_MANY_REDIRECTS => (APPLICATION, "http.response.redirect_loop"),
        ERR_INVALID_RESPONSE | ERR_INVALID_HTTP_RESPONSE => (APPLICATION, "http.response.invalid"),
        ERR_EMPTY_RESPONSE => (APPLICATION, "http.response.invalid.empty"),
        ERR_CONTENT_LENGTH_MISMATCH => {
            (APPLICATION, "http.response.invalid.content_length_mismatch")
        }
        ERR_INCOMPLETE_CHUNKED_ENCODING => {
            (APPLICATION, "http.response.invalid.incomplete_chunked_encoding")
        }
        ERR_INVALID_CHUNKED_ENCODING => {
            (APPLICATION, "http.response.invalid.invalid_chunked_encoding")
        }
        ERR_REQUEST_RANGE_NOT_SATISFIABLE => (APPLICATION, "http.request.range_not_satisfiable"),
        ERR_RESPONSE_HEADERS_TRUNCATED => (APPLICATION, "http.response.headers.truncated"),
        ERR_RESPONSE_HEADERS_MULTIPLE_CONTENT_DISPOSITION => {
            (APPLICATION, "http.response.headers.multiple_content_disposition")
        }
        ERR_RESPONSE_HEADERS_MULTIPLE_CONTENT_LENGTH => {
            (APPLICATION, "http.response.headers.multiple_content_length")
        }
        ERR_ABORTED => (APPLICATION, "abandoned"),
        // The pinned-key error is handled explicitly above.
        _ if error <= ERR_CERT_BEGIN && error > ERR_CERT_END => (CONNECTION, "unknown"),
        _ => (APPLICATION, "unknown"),
    }
}

fn plan_report(
    error: i32,
    status: i32,
    upload: bool,
    subdomain: bool,
    address_changed: bool,
) -> ffi::Report {
    // ReportingUploader cancels its request as soon as the headers arrive.
    let error = if upload && error == ERR_ABORTED { OK } else { error };
    let http_error = (400..600).contains(&status);
    let (mut phase, mut kind) =
        if http_error { (APPLICATION, "http.error") } else { phase_and_kind(error) };

    // Apply the subdomain restriction before any address-based downgrade.
    let discard = subdomain && phase != DNS;
    let clear_response = phase != DNS && address_changed;
    if clear_response {
        phase = DNS;
        kind = "dns.address_changed";
    }

    ffi::Report {
        phase,
        kind,
        discard,
        clear_response,
        // A downgraded report has a zero HTTP status for sampling purposes.
        success: error == OK && (!http_error || clear_response),
    }
}
