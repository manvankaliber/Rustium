// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use super::*;

#[test]
fn alias_ignores_service_validation_but_not_wire_framing() {
    let empty_alpn = [0, 1, 0, 0];
    let repeated_alpn = [0, 1, 0, 0, 0, 1, 0, 0];
    let alias = |params: &[u8]| parse_record(&[0, 0], params, RecordForm::Alias).valid;
    assert!(!parse_record(&[0, 1], &empty_alpn, RecordForm::Service).valid);
    assert!(alias(&empty_alpn));
    assert!(!alias(&repeated_alpn));
    assert!(!alias(&[0, 1, 0, 2, 1]));
    assert!(!parse_record(&[0, 0], &[], RecordForm::Service).valid);
    assert!(!parse_record(&[0, 1], &[], RecordForm::Alias).valid);
}

#[test]
fn binary_alpn_and_gapped_keys_are_preserved() {
    let bytes = [
        0, 0, 0, 2, 0x36, 0x6a, // mandatory trust-anchor ID
        0, 1, 0, 3, 2, 0xff, 0x00, // opaque ALPN
        0, 7, 0, 0, // unknown, ignored
        0x36, 0x6a, 0, 3, 2, 0xff, 0x81, // trust anchor
    ];
    let result = parse_record(&[0, 1], &bytes, RecordForm::Service);
    assert!(result.valid);
    assert!(supported(TRUST_ANCHOR_IDS));
    assert!(!supported(7));
    assert_eq!(result.mandatory_keys, [TRUST_ANCHOR_IDS]);
    let read = |r: &ByteRange| &bytes[r.offset..r.offset + r.length];
    assert_eq!(read(&result.alpn_ids[0]), [0xff, 0]);
    assert_eq!(read(&result.trust_anchor_ids[0]), [0xff, 0x81]);
}
