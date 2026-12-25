// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::reporting_header_parser")]
mod ffi {
    enum UrlAction {
        Reject,
        Resolve,
        Parse,
    }

    enum GroupAction {
        Ignore,
        Remove,
        Parse,
    }

    enum SubdomainAction {
        Reject,
        Include,
        Exclude,
    }

    extern "Rust" {
        fn endpoint_url_action(value: &[u8], is_document_endpoint: bool) -> UrlAction;
        fn valid_endpoint_url(is_valid: bool, is_cryptographic: bool) -> bool;
        fn valid_endpoint_parameter(value: i32) -> bool;
        fn report_to_group_action(max_age: i32) -> GroupAction;
        fn subdomain_action(requested: bool, has_registry: bool) -> SubdomainAction;
    }
}

fn endpoint_url_action(value: &[u8], is_document_endpoint: bool) -> ffi::UrlAction {
    match value {
        [] if is_document_endpoint => ffi::UrlAction::Reject,
        [b'/'] => ffi::UrlAction::Resolve,
        [b'/', second, ..] if *second != b'/' => ffi::UrlAction::Resolve,
        _ => ffi::UrlAction::Parse,
    }
}

fn valid_endpoint_url(is_valid: bool, is_cryptographic: bool) -> bool {
    is_valid && is_cryptographic
}

fn valid_endpoint_parameter(value: i32) -> bool {
    value >= 0
}

fn report_to_group_action(max_age: i32) -> ffi::GroupAction {
    if max_age < 0 {
        ffi::GroupAction::Ignore
    } else if max_age == 0 {
        ffi::GroupAction::Remove
    } else {
        ffi::GroupAction::Parse
    }
}

fn subdomain_action(requested: bool, has_registry: bool) -> ffi::SubdomainAction {
    if !requested {
        ffi::SubdomainAction::Exclude
    } else if has_registry {
        ffi::SubdomainAction::Include
    } else {
        // An eTLD cannot configure endpoints for its subdomains.
        ffi::SubdomainAction::Reject
    }
}
