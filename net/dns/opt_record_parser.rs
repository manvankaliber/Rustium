// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::opt_record_parser")]
mod ffi {
    struct ParsedOption {
        data_offset: usize,
        data_size: u16,
        code: u16,
        ede_info_code: u16,
        ede_text_size: u16,
    }

    struct ParsedOptions {
        valid: bool,
        // Options in wire order, up to the first parse failure.
        options: Vec<ParsedOption>,
    }

    struct ParsedEde {
        valid: bool,
        info_code: u16,
        extra_text_size: usize,
    }

    extern "Rust" {
        fn parse_options(input: &[u8], ede_code: u16) -> ParsedOptions;
        fn parse_ede(input: &[u8]) -> ParsedEde;
        fn classify_ede_info_code(info_code: u16, unrecognized_code: u16) -> u16;
        fn write_option(code: u16, data: &[u8], output: &mut [u8]) -> bool;
        fn write_ede(info_code: u16, extra_text: &[u8], output: &mut [u8]) -> bool;
    }
}

use ffi::{ParsedEde, ParsedOption, ParsedOptions};

const OPTION_HEADER_SIZE: usize = 4;
const EDE_INFO_CODE_SIZE: usize = 2;

fn parse_options(input: &[u8], ede_code: u16) -> ParsedOptions {
    let mut parsed = ParsedOptions { valid: false, options: Vec::new() };
    let mut remaining = input;
    while !remaining.is_empty() {
        let [code_hi, code_lo, size_hi, size_lo, after_header @ ..] = remaining else {
            return parsed;
        };
        let code = u16::from_be_bytes([*code_hi, *code_lo]);
        let data_size = u16::from_be_bytes([*size_hi, *size_lo]);
        let Some((data, rest)) = after_header.split_at_checked(usize::from(data_size)) else {
            return parsed;
        };
        let (ede_info_code, ede_text_size) = if code == ede_code {
            let Some((info_code, extra_text_size)) = parse_ede_data(data) else {
                return parsed;
            };
            // Text occupies a suffix of the u16-sized option payload.
            (info_code, extra_text_size as u16)
        } else {
            (0, 0)
        };
        parsed.options.push(ParsedOption {
            data_offset: input.len() - after_header.len(),
            data_size,
            code,
            ede_info_code,
            ede_text_size,
        });
        remaining = rest;
    }
    parsed.valid = true;
    parsed
}

fn parse_ede(input: &[u8]) -> ParsedEde {
    match parse_ede_data(input) {
        Some((info_code, extra_text_size)) => ParsedEde { valid: true, info_code, extra_text_size },
        None => ParsedEde { valid: false, info_code: 0, extra_text_size: 0 },
    }
}

fn parse_ede_data(input: &[u8]) -> Option<(u16, usize)> {
    let [code_hi, code_lo, extra_text @ ..] = input else {
        return None;
    };
    if !valid_ede_text(extra_text) {
        return None;
    }
    Some((u16::from_be_bytes([*code_hi, *code_lo]), extra_text.len()))
}

fn valid_ede_text(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    // Chromium's base::IsStringUTF8 also rejects Unicode noncharacters.
    !text.chars().any(|character| {
        let code_point = u32::from(character);
        (0xfdd0..=0xfdef).contains(&code_point) || code_point & 0xfffe == 0xfffe
    })
}

fn classify_ede_info_code(info_code: u16, unrecognized_code: u16) -> u16 {
    info_code.min(unrecognized_code)
}

fn write_option(code: u16, data: &[u8], output: &mut [u8]) -> bool {
    let Some((header, payload)) = output.split_at_mut_checked(OPTION_HEADER_SIZE) else {
        return false;
    };
    if payload.len() != data.len() {
        return false;
    }
    let [code_hi, code_lo] = code.to_be_bytes();
    // Match AddOpt's truncation to the wire length while copying the full payload.
    let [size_hi, size_lo] = (data.len() as u16).to_be_bytes();
    header.copy_from_slice(&[code_hi, code_lo, size_hi, size_lo]);
    payload.copy_from_slice(data);
    true
}

fn write_ede(info_code: u16, extra_text: &[u8], output: &mut [u8]) -> bool {
    let Some((code, text)) = output.split_at_mut_checked(EDE_INFO_CODE_SIZE) else {
        return false;
    };
    if text.len() != extra_text.len() || !valid_ede_text(extra_text) {
        return false;
    }
    code.copy_from_slice(&info_code.to_be_bytes());
    text.copy_from_slice(extra_text);
    true
}
