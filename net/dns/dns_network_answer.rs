// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use std::{collections::BTreeMap, collections::VecDeque};

use super::*;

#[test]
fn disjoint_aliases_and_wrong_owner_are_distinct_errors() {
    let mut chain = new_alias_chain();
    assert!(chain.insert(b"query", b"Target", true, 0));
    assert!(!chain.insert(b"QUERY", b"other", true, 1));
    let record = |owner| DataRecord { owner, ttl: 30, has_payload: true };
    assert!(chain.validate(b"QUERY", &[record(b"tArGeT")]).error == AnswerError::Ok);
    let records = [record(b"tArGeT"), record(b"another")];
    assert!(chain.validate(b"query", &records).error == AnswerError::NameMismatch);
    assert!(chain.insert(b"unrelated", b"bad", false, 1));
    assert!(chain.validate(b"query", &records).error == AnswerError::BadAliasChain);
}

#[test]
fn weighted_draw_zero_can_choose_zero_weight_target() {
    let mut order = order_srv(&[
        SrvTarget { priority: 1, weight: 0 },
        SrvTarget { priority: 1, weight: 4 },
        SrvTarget { priority: 1, weight: 1 },
        SrvTarget { priority: 2, weight: 0 },
    ]);
    assert_eq!(order.draw_bound(), 6);
    assert_eq!(order.pick(0), 6);
    assert_eq!(order.pick(5), 0);
    assert_eq!(finish_srv(order), [0, 2, 1, 3]);
}

#[test]
fn negative_results_require_an_eligible_rcode_and_no_data() {
    assert!(!negative_ttl(3, true, &[60]).present);
    assert!(!negative_ttl(2, false, &[60]).present);
    assert!(!negative_ttl(0, false, &[]).present);
    for code in [0, 3] {
        let ttl = negative_ttl(code, false, &[60, 0, 10]);
        assert!(ttl.present);
        assert_eq!(ttl.seconds, 0);
    }
}
