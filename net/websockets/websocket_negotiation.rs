// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// The extension library also builds this core for its standalone C++ API.
#[allow(dead_code)]
mod websocket_extension_rust_core;

#[cxx::bridge(namespace = "net::websocket_negotiation")]
mod ffi {
    #[repr(u8)]
    #[derive(PartialEq, Eq)]
    enum ResponseMode {
        Http1,
        ExtendedConnect,
    }

    enum ResponseAction {
        ValidateUpgrade,
        Authenticate,
        InvalidStatusLine,
        UnexpectedStatus,
    }

    #[repr(u8)]
    enum UpgradeOutcome {
        Connected,
        InvalidStatusLine,
        FailedUpgrade,
        FailedAccept,
        FailedConnection,
        FailedSubprotocol,
        FailedExtensions,
    }

    struct HeaderValue<'a> {
        bytes: &'a [u8],
    }

    struct UpgradeInput<'a> {
        mode: ResponseMode,
        status_line: &'a [u8],
        upgrade: &'a [HeaderValue<'a>],
        accept: &'a [HeaderValue<'a>],
        connection: &'a [HeaderValue<'a>],
        expected_accept: &'a [u8],
        received_protocols: &'a [HeaderValue<'a>],
        requested_protocols: &'a [HeaderValue<'a>],
        received_extensions: &'a [HeaderValue<'a>],
    }

    struct Parameter<'a> {
        name: &'a [u8],
        value: &'a [u8],
    }

    #[derive(Default)]
    struct WindowBits {
        bits: i16,
        specified: bool,
        has_value: bool,
    }

    #[derive(Default)]
    struct DeflateState {
        server_no_context_takeover: bool,
        client_no_context_takeover: bool,
        server_window: WindowBits,
        client_window: WindowBits,
    }

    struct SerializedParameter {
        name: &'static str,
        value: String,
    }

    struct SerializedDeflate {
        name: &'static str,
        parameters: Vec<SerializedParameter>,
    }

    #[derive(Default)]
    struct HeaderResult {
        value: Vec<u8>,
        failure: Vec<u8>,
    }

    #[derive(Default)]
    struct ExtensionsResult {
        header: HeaderResult,
        update_deflate: bool,
        deflate: DeflateState,
    }

    struct UpgradeResult {
        outcome: UpgradeOutcome,
        failure: Vec<u8>,
        subprotocol: Vec<u8>,
        extensions: Vec<u8>,
        update_deflate: bool,
        deflate: DeflateState,
    }

    extern "Rust" {
        fn is_valid_window_bits(bits: i32) -> bool;
        fn initialize_deflate(
            name: &[u8],
            parameters: &[Parameter],
            state: &mut DeflateState,
        ) -> String;
        fn deflate_response_error(state: &DeflateState) -> &'static str;
        fn compatible_deflate(request: &DeflateState, response: &DeflateState) -> bool;
        fn serialize_deflate(state: &DeflateState) -> SerializedDeflate;
        fn join_header_values(values: &[HeaderValue]) -> Vec<u8>;
        fn multiple_header_values_message(name: &[u8]) -> Vec<u8>;
        fn validate_subprotocol(
            received: &[HeaderValue],
            requested: &[HeaderValue],
        ) -> HeaderResult;
        fn validate_extensions(received: &[HeaderValue]) -> ExtensionsResult;
        fn classify_response(mode: ResponseMode, status: i32, is_http_0_9: bool) -> ResponseAction;
        fn validate_upgrade(input: &UpgradeInput) -> UpgradeResult;
    }
}

use ffi::{
    DeflateState, ExtensionsResult, HeaderResult, HeaderValue, Parameter, ResponseAction,
    ResponseMode, SerializedDeflate, SerializedParameter, UpgradeInput, UpgradeOutcome,
    UpgradeResult, WindowBits,
};

const DEFLATE: &str = "permessage-deflate";
const SERVER_NO_CONTEXT_TAKEOVER: &str = "server_no_context_takeover";
const CLIENT_NO_CONTEXT_TAKEOVER: &str = "client_no_context_takeover";
const SERVER_MAX_WINDOW_BITS: &str = "server_max_window_bits";
const CLIENT_MAX_WINDOW_BITS: &str = "client_max_window_bits";

fn is_valid_window_bits(bits: i32) -> bool {
    (8..=15).contains(&bits)
}

fn parse_window_bits(value: &[u8]) -> Option<i16> {
    if value.first() == Some(&b'0') || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let bits = std::str::from_utf8(value).ok()?.parse::<i16>().ok()?;
    is_valid_window_bits(i32::from(bits)).then_some(bits)
}

enum ParameterError {
    Duplicate,
    Invalid,
}

fn set_no_context_takeover(flag: &mut bool, value: &[u8]) -> Result<(), ParameterError> {
    if *flag {
        return Err(ParameterError::Duplicate);
    }
    if !value.is_empty() {
        return Err(ParameterError::Invalid);
    }
    *flag = true;
    Ok(())
}

fn set_window_bits(
    window: &mut WindowBits,
    value: &[u8],
    allow_empty: bool,
) -> Result<(), ParameterError> {
    if window.specified {
        return Err(ParameterError::Duplicate);
    }
    if allow_empty && value.is_empty() {
        window.specified = true;
    } else {
        let bits = parse_window_bits(value).ok_or(ParameterError::Invalid)?;
        *window = WindowBits { bits, specified: true, has_value: true };
    }
    Ok(())
}

fn initialize<'a>(
    name: &[u8],
    parameters: impl IntoIterator<Item = (&'a [u8], &'a [u8])>,
    state: &mut DeflateState,
) -> String {
    *state = DeflateState::default();
    if name != DEFLATE.as_bytes() {
        return "extension name doesn't match".into();
    }
    for (name, value) in parameters {
        let name = std::str::from_utf8(name).unwrap_or_default();
        let result = match name {
            SERVER_NO_CONTEXT_TAKEOVER => {
                set_no_context_takeover(&mut state.server_no_context_takeover, value)
            }
            CLIENT_NO_CONTEXT_TAKEOVER => {
                set_no_context_takeover(&mut state.client_no_context_takeover, value)
            }
            SERVER_MAX_WINDOW_BITS => set_window_bits(&mut state.server_window, value, false),
            CLIENT_MAX_WINDOW_BITS => set_window_bits(&mut state.client_window, value, true),
            _ => return "Received an unexpected permessage-deflate extension parameter".into(),
        };
        match result {
            Err(ParameterError::Duplicate) => {
                return format!("Received duplicate permessage-deflate extension parameter {name}");
            }
            Err(ParameterError::Invalid) => {
                return format!("Received invalid {name} parameter");
            }
            Ok(()) => {}
        }
    }
    String::new()
}

fn initialize_deflate(
    name: &[u8],
    parameters: &[Parameter<'_>],
    state: &mut DeflateState,
) -> String {
    initialize(name, parameters.iter().map(|p| (p.name, p.value)), state)
}

fn deflate_response_error(state: &DeflateState) -> &'static str {
    if state.client_window.specified && !state.client_window.has_value {
        "client_max_window_bits must have value"
    } else {
        ""
    }
}

fn compatible_deflate(request: &DeflateState, response: &DeflateState) -> bool {
    (!request.server_no_context_takeover || response.server_no_context_takeover)
        && (!request.server_window.specified
            || (response.server_window.specified
                && request.server_window.bits >= response.server_window.bits))
        && (request.client_window.specified || !response.client_window.specified)
}

fn serialize_deflate(state: &DeflateState) -> SerializedDeflate {
    let mut parameters = Vec::new();
    if state.server_no_context_takeover {
        parameters
            .push(SerializedParameter { name: SERVER_NO_CONTEXT_TAKEOVER, value: String::new() });
    }
    if state.client_no_context_takeover {
        parameters
            .push(SerializedParameter { name: CLIENT_NO_CONTEXT_TAKEOVER, value: String::new() });
    }
    if state.server_window.specified {
        parameters.push(SerializedParameter {
            name: SERVER_MAX_WINDOW_BITS,
            value: state.server_window.bits.to_string(),
        });
    }
    if state.client_window.specified {
        parameters.push(SerializedParameter {
            name: CLIENT_MAX_WINDOW_BITS,
            value: if state.client_window.has_value {
                state.client_window.bits.to_string()
            } else {
                String::new()
            },
        });
    }
    SerializedDeflate { name: DEFLATE, parameters }
}

fn join_header_values(values: &[HeaderValue<'_>]) -> Vec<u8> {
    let Some((first, rest)) = values.split_first() else {
        return Vec::new();
    };
    let size = first.bytes.len() + rest.iter().map(|value| 2 + value.bytes.len()).sum::<usize>();
    let mut joined = Vec::with_capacity(size);
    joined.extend_from_slice(first.bytes);
    for value in rest {
        joined.extend_from_slice(b", ");
        joined.extend_from_slice(value.bytes);
    }
    joined
}

fn multiple_header_values_message(name: &[u8]) -> Vec<u8> {
    [b"'", name, b"' header must not appear more than once in a response"].concat()
}

fn validate_subprotocol(
    received: &[HeaderValue<'_>],
    requested: &[HeaderValue<'_>],
) -> HeaderResult {
    let mut result = HeaderResult::default();
    result.failure = match received {
        [] if requested.is_empty() => Vec::new(),
        [] => b"Sent non-empty 'Sec-WebSocket-Protocol' header but no response was received".to_vec(),
        [value, ..] if requested.is_empty() => [
            &b"Response must not include 'Sec-WebSocket-Protocol' header if not present in request: "[..],
            value.bytes,
        ]
        .concat(),
        [value, ..] if !requested.iter().any(|offer| offer.bytes == value.bytes) => [
            &b"'Sec-WebSocket-Protocol' header value '"[..],
            value.bytes,
            b"' in response does not match any of sent values",
        ]
        .concat(),
        [value] => {
            result.value = value.bytes.to_vec();
            Vec::new()
        }
        _ => multiple_header_values_message(b"Sec-WebSocket-Protocol"),
    };
    result
}

fn validate_extensions(received: &[HeaderValue<'_>]) -> ExtensionsResult {
    let mut result = ExtensionsResult::default();
    for header in received {
        let Some(extensions) = websocket_extension_rust_core::parse(header.bytes) else {
            result.header.failure = [
                &b"'Sec-WebSocket-Extensions' header value is rejected by the parser: "[..],
                header.bytes,
            ]
            .concat();
            return result;
        };
        for extension in extensions {
            if extension.name != DEFLATE.as_bytes() {
                result.header.failure = [
                    &b"Found an unsupported extension '"[..],
                    extension.name,
                    b"' in 'Sec-WebSocket-Extensions' header",
                ]
                .concat();
                return result;
            }
            if result.update_deflate {
                result.header.failure = b"Received duplicate permessage-deflate response".to_vec();
                return result;
            }
            // Return the state even if this extension or a later header fails.
            result.update_deflate = true;
            let failure = initialize(
                extension.name,
                extension.parameters.iter().map(|(name, value)| (*name, value.as_ref())),
                &mut result.deflate,
            );
            // The client offer permits every valid permessage-deflate response.
            let failure =
                if failure.is_empty() { deflate_response_error(&result.deflate) } else { &failure };
            if !failure.is_empty() {
                result.header.failure =
                    [&b"Error in permessage-deflate: "[..], failure.as_bytes()].concat();
                return result;
            }
        }
    }
    result.header.value = join_header_values(received);
    result
}

fn classify_response(mode: ResponseMode, status: i32, is_http_0_9: bool) -> ResponseAction {
    match (mode, status) {
        (ResponseMode::Http1, 101) | (ResponseMode::ExtendedConnect, 200) => {
            ResponseAction::ValidateUpgrade
        }
        // Authentication challenges must reach the HTTP transaction. Other responses are rejected.
        (_, 401 | 407) => ResponseAction::Authenticate,
        // HTTP/0.9 represents an invalid status line rather than a real response code.
        (ResponseMode::Http1, _) if is_http_0_9 => ResponseAction::InvalidStatusLine,
        _ => ResponseAction::UnexpectedStatus,
    }
}

fn missing_header_message(name: &[u8]) -> Vec<u8> {
    [b"'", name, b"' header is missing"].concat()
}

fn single_header_value<'a>(values: &[HeaderValue<'a>], name: &[u8]) -> Result<&'a [u8], Vec<u8>> {
    match values {
        [] => Err(missing_header_message(name)),
        [value] => Ok(value.bytes),
        _ => Err(multiple_header_values_message(name)),
    }
}

fn validate_http1_headers(input: &UpgradeInput<'_>) -> Result<(), (UpgradeOutcome, Vec<u8>)> {
    let upgrade = single_header_value(input.upgrade, b"Upgrade")
        .map_err(|failure| (UpgradeOutcome::FailedUpgrade, failure))?;
    if !upgrade.eq_ignore_ascii_case(b"websocket") {
        return Err((
            UpgradeOutcome::FailedUpgrade,
            [&b"'Upgrade' header value is not 'WebSocket': "[..], upgrade].concat(),
        ));
    }

    let accept = single_header_value(input.accept, b"Sec-WebSocket-Accept")
        .map_err(|failure| (UpgradeOutcome::FailedAccept, failure))?;
    if accept != input.expected_accept {
        return Err((
            UpgradeOutcome::FailedAccept,
            b"Incorrect 'Sec-WebSocket-Accept' header value".to_vec(),
        ));
    }

    if input.connection.is_empty() {
        return Err((UpgradeOutcome::FailedConnection, missing_header_message(b"Connection")));
    }
    // Chromium enumerates the tokens in each Connection field in wire order.
    if !input.connection.iter().any(|value| value.bytes.eq_ignore_ascii_case(b"Upgrade")) {
        return Err((
            UpgradeOutcome::FailedConnection,
            b"'Connection' header value must contain 'Upgrade'".to_vec(),
        ));
    }
    Ok(())
}

fn validate_upgrade(input: &UpgradeInput<'_>) -> UpgradeResult {
    let mut result = UpgradeResult {
        outcome: UpgradeOutcome::Connected,
        failure: Vec::new(),
        subprotocol: Vec::new(),
        extensions: Vec::new(),
        update_deflate: false,
        deflate: DeflateState::default(),
    };

    if input.mode == ResponseMode::Http1 {
        if let Err((outcome, failure)) = validate_http1_headers(input) {
            result.outcome = outcome;
            result.failure = failure;
            return result;
        }
    } else if input.status_line != b"HTTP/1.1 200" {
        // HTTP/2 and HTTP/3 use a synthesized HTTP/1.1 status line. The caller
        // reports the handshake error prefix with an empty detail here.
        result.outcome = UpgradeOutcome::InvalidStatusLine;
        return result;
    }

    let subprotocol = validate_subprotocol(input.received_protocols, input.requested_protocols);
    if !subprotocol.failure.is_empty() {
        result.outcome = UpgradeOutcome::FailedSubprotocol;
        result.failure = subprotocol.failure;
        return result;
    }
    result.subprotocol = subprotocol.value;

    let extensions = validate_extensions(input.received_extensions);
    result.extensions = extensions.header.value;
    result.update_deflate = extensions.update_deflate;
    result.deflate = extensions.deflate;
    if !extensions.header.failure.is_empty() {
        result.outcome = UpgradeOutcome::FailedExtensions;
        result.failure = extensions.header.failure;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_failure_carries_only_the_state_initialized_so_far() {
        let valid = HeaderValue { bytes: b"permessage-deflate; server_max_window_bits=10" };
        let duplicate = HeaderValue { bytes: b"permessage-deflate; client_no_context_takeover" };
        let result = validate_extensions(&[valid, duplicate]);
        assert_eq!(
            result.header.failure.as_slice(),
            b"Received duplicate permessage-deflate response",
        );
        assert!(result.update_deflate);
        assert_eq!(result.deflate.server_window.bits, 10);
        assert!(!result.deflate.client_no_context_takeover);
        assert!(result.header.value.is_empty());

        let bad_parameter = HeaderValue {
            bytes: b"permessage-deflate; client_no_context_takeover; server_max_window_bits=09",
        };
        let result = validate_extensions(&[bad_parameter]);
        assert_eq!(
            result.header.failure.as_slice(),
            b"Error in permessage-deflate: Received invalid server_max_window_bits parameter",
        );
        assert!(result.update_deflate);
        assert!(result.deflate.client_no_context_takeover);
        assert!(!result.deflate.server_window.specified);

        let bad_syntax = HeaderValue { bytes: b"permessage-deflate, \xff" };
        let result = validate_extensions(&[bad_syntax]);
        assert_eq!(
            result.header.failure.as_slice(),
            b"'Sec-WebSocket-Extensions' header value is rejected by the parser: permessage-deflate, \xff",
        );
        assert!(!result.update_deflate);
    }

    #[test]
    fn subprotocol_preserves_bytes_and_checks_the_first_value_before_duplicates() {
        let opaque = b"\xff\0";
        let requested = [HeaderValue { bytes: opaque }];
        let matched = validate_subprotocol(&[HeaderValue { bytes: opaque }], &requested);
        assert_eq!(matched.value.as_slice(), opaque);
        assert!(matched.failure.is_empty());

        let received = [HeaderValue { bytes: b"\x80\0" }, HeaderValue { bytes: opaque }];
        let rejected = validate_subprotocol(&received, &requested);
        assert_eq!(
            rejected.failure.as_slice(),
            b"'Sec-WebSocket-Protocol' header value '\x80\0' in response does not match any of sent values",
        );
        assert!(rejected.value.is_empty());
    }
}
