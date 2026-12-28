// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::redirect_policy")]
mod ffi {
    enum ReferrerAction {
        Clear,
        Keep,
        Origin,
        InvalidPolicy,
    }

    enum RedirectTargetAction {
        TooManyRedirects,
        InvalidUrl,
        CheckSafety,
    }

    struct HeaderName<'a> {
        name: &'a str,
    }

    struct RedirectTransition {
        rewrite_method_to_get: bool,
        copy_fragment: bool,
        update_site_for_cookies: bool,
    }

    extern "Rust" {
        fn redirect_transition(
            method: &[u8],
            status: i32,
            original_valid: bool,
            original_has_fragment: bool,
            destination_has_fragment: bool,
            copy_fragment: bool,
            first_party_url_policy: i32,
        ) -> RedirectTransition;
        fn request_body_headers_to_remove(
            original_method: &[u8],
            new_method: &[u8],
        ) -> &'static [HeaderName<'static>];
        fn origin_header_to_reset(same_origin: bool) -> &'static str;
        fn synthesize_redirect_headers(
            status: i32,
            location: &[u8],
            reason: &[u8],
            has_origin: bool,
            origin: &[u8],
        ) -> Vec<u8>;
        fn upgrade_scheme(current_scheme: &[u8]) -> &'static str;
        fn referrer_action(
            policy: i32,
            stripped_length: usize,
            same_origin: bool,
            is_downgrade: bool,
        ) -> ReferrerAction;
        fn redirect_target_action(redirect_limit: i32, valid_url: bool) -> RedirectTargetAction;
    }
}

fn redirect_transition(
    method: &[u8],
    status: i32,
    original_valid: bool,
    original_has_fragment: bool,
    destination_has_fragment: bool,
    copy_fragment: bool,
    first_party_url_policy: i32,
) -> ffi::RedirectTransition {
    const UPDATE_URL_ON_REDIRECT: i32 = 1;

    ffi::RedirectTransition {
        // HTTP-redirect fetch, step 12.
        rewrite_method_to_get: (status == 303 && method != b"HEAD")
            || (matches!(status, 301 | 302) && method == b"POST"),
        copy_fragment: original_valid
            && original_has_fragment
            && !destination_has_fragment
            && copy_fragment,
        update_site_for_cookies: first_party_url_policy == UPDATE_URL_ON_REDIRECT,
    }
}

fn request_body_headers_to_remove(
    original_method: &[u8],
    new_method: &[u8],
) -> &'static [ffi::HeaderName<'static>] {
    // A method change discards the upload and its headers. Origin is dropped
    // because requests converted to GET do not carry the original Origin.
    const HEADERS: &[ffi::HeaderName<'static>] = &[
        ffi::HeaderName { name: "Origin" },
        ffi::HeaderName { name: "Content-Length" },
        ffi::HeaderName { name: "Content-Type" },
        ffi::HeaderName { name: "Content-Encoding" },
        ffi::HeaderName { name: "Content-Language" },
        ffi::HeaderName { name: "Content-Location" },
    ];
    if original_method == new_method {
        &[]
    } else {
        HEADERS
    }
}

fn origin_header_to_reset(same_origin: bool) -> &'static str {
    // Prevent reflecting an Origin through another origin and back to the
    // original server. HTTP-redirect fetch, step 10.
    if same_origin {
        ""
    } else {
        "Origin"
    }
}

fn before_nul(bytes: &[u8]) -> &[u8] {
    // Match the native %s formatting, including embedded NUL handling.
    bytes.split(|&byte| byte == 0).next().unwrap_or_default()
}

fn synthesize_redirect_headers(
    status: i32,
    location: &[u8],
    reason: &[u8],
    has_origin: bool,
    origin: &[u8],
) -> Vec<u8> {
    let mut fields = format!("HTTP/1.1 {status} Internal Redirect\nLocation: ").into_bytes();
    fields.extend_from_slice(before_nul(location));
    fields.extend_from_slice(
        b"\nCross-Origin-Resource-Policy: Cross-Origin\nNon-Authoritative-Reason: ",
    );
    fields.extend_from_slice(before_nul(reason));

    if has_origin {
        fields.extend_from_slice(b"\nAccess-Control-Allow-Origin: ");
        fields.extend_from_slice(before_nul(origin));
        fields.extend_from_slice(b"\nAccess-Control-Allow-Credentials: true");
    }
    fields
}

fn upgrade_scheme(current_scheme: &[u8]) -> &'static str {
    if current_scheme == b"http" {
        "https"
    } else {
        ""
    }
}

fn referrer_action(
    policy: i32,
    stripped_length: usize,
    same_origin: bool,
    is_downgrade: bool,
) -> ffi::ReferrerAction {
    use ffi::ReferrerAction;
    // Values match net::ReferrerPolicy, checked in referrer_policy.cc.
    let origin_only = match policy {
        0 | 1 | 6 if is_downgrade => return ReferrerAction::Clear,
        5 if !same_origin => return ReferrerAction::Clear,
        7 => return ReferrerAction::Clear,
        0 | 3 | 5 => false,
        1 | 2 => !same_origin,
        4 | 6 => true,
        _ => return ReferrerAction::InvalidPolicy,
    };

    // Referrer Policy: referrers exceeding 4096 bytes are reduced to origin.
    if origin_only || stripped_length > 4096 {
        ReferrerAction::Origin
    } else {
        ReferrerAction::Keep
    }
}

fn redirect_target_action(redirect_limit: i32, valid_url: bool) -> ffi::RedirectTargetAction {
    use ffi::RedirectTargetAction;
    if redirect_limit <= 0 {
        RedirectTargetAction::TooManyRedirects
    } else if !valid_url {
        RedirectTargetAction::InvalidUrl
    } else {
        RedirectTargetAction::CheckSafety
    }
}
