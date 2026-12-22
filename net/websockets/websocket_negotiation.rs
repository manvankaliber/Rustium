// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// The extension library also builds this core for its standalone C++ API.
#[allow(dead_code)]
mod websocket_extension_rust_core;

#[cxx::bridge(namespace = "net::websocket_negotiation")]
mod ffi {
    struct HeaderValue<'a> {
        bytes: &'a [u8],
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
    }
}

use ffi::{
    DeflateState, ExtensionsResult, HeaderResult, HeaderValue, Parameter, SerializedDeflate,
    SerializedParameter, WindowBits,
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
