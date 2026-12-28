// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::no_vary_search")]
mod ffi {
    enum MemberKind {
        Other,
        False,
        True,
        List,
    }

    struct DictionaryMember<'a> {
        key: &'a [u8],
        kind: MemberKind,
        list_begin: usize,
        list_end: usize,
    }

    enum DictionaryStatus {
        Ok,
        DefaultValue,
        UnknownKey,
        NonBooleanKeyOrder,
        ParamsNotStringList,
        ExceptNotStringList,
        ExceptWithoutTrueParams,
    }

    struct ParsedRules {
        status: DictionaryStatus,
        vary_on_key_order: bool,
        vary_by_default: bool,
        // The member count denotes the absence of an affected-parameter list.
        affected_member: usize,
    }

    struct Bytes<'a> {
        data: &'a [u8],
    }

    struct QueryParam<'a> {
        key: &'a [u8],
        escaped_value: &'a [u8],
    }

    struct ValuePair {
        left: usize,
        right: usize,
    }

    struct QueryComparison {
        same_keys: bool,
        values_to_compare: Vec<ValuePair>,
    }

    extern "Rust" {
        fn has_unrecognized_keys(members: &[DictionaryMember<'_>]) -> bool;
        fn has_boolean_params(members: &[DictionaryMember<'_>]) -> bool;
        fn parse_dictionary(
            members: &[DictionaryMember<'_>],
            item_is_string: &[u8],
            reject_unknown: bool,
        ) -> ParsedRules;

        fn same_base_url(left: &[u8], right: &[u8]) -> bool;
        fn retained_indices(
            query: &[QueryParam<'_>],
            affected: &[Bytes<'_>],
            vary_by_default: bool,
            vary_on_key_order: bool,
        ) -> Vec<usize>;
        fn compare_queries(
            left: &[QueryParam<'_>],
            right: &[QueryParam<'_>],
            affected: &[Bytes<'_>],
            vary_by_default: bool,
            vary_on_key_order: bool,
        ) -> QueryComparison;
        fn serialize_query(
            query: &[QueryParam<'_>],
            decoded_values: &[Bytes<'_>],
            order: &[usize],
        ) -> Vec<u8>;
    }
}

use ffi::{
    Bytes, DictionaryMember, DictionaryStatus, MemberKind, ParsedRules, QueryComparison,
    QueryParam, ValuePair,
};

const KEY_ORDER: &[u8] = b"key-order";
const PARAMS: &[u8] = b"params";
const EXCEPT: &[u8] = b"except";

fn has_unrecognized_keys(members: &[DictionaryMember<'_>]) -> bool {
    members.iter().any(|member| !matches!(member.key, KEY_ORDER | PARAMS | EXCEPT))
}

fn has_boolean_params(members: &[DictionaryMember<'_>]) -> bool {
    members
        .iter()
        .find(|member| member.key == PARAMS)
        .is_some_and(|member| matches!(member.kind, MemberKind::True | MemberKind::False))
}

fn parse_dictionary(
    members: &[DictionaryMember<'_>],
    item_is_string: &[u8],
    reject_unknown: bool,
) -> ParsedRules {
    let mut rules = ParsedRules {
        status: DictionaryStatus::Ok,
        vary_on_key_order: true,
        vary_by_default: true,
        affected_member: members.len(),
    };
    if let Err(status) = apply_dictionary(members, item_is_string, reject_unknown, &mut rules) {
        rules.status = status;
    }
    rules
}

fn apply_dictionary(
    members: &[DictionaryMember<'_>],
    item_is_string: &[u8],
    reject_unknown: bool,
    rules: &mut ParsedRules,
) -> Result<(), DictionaryStatus> {
    if reject_unknown {
        return Err(DictionaryStatus::UnknownKey);
    }

    // Match Dictionary's first-entry lookup and validate directives in a fixed
    // order, independent of their order on the wire.
    let find = |key| members.iter().enumerate().find(|(_, member)| member.key == key);
    let is_string_list = |member: &DictionaryMember<'_>| {
        member.kind == MemberKind::List
            && item_is_string[member.list_begin..member.list_end].iter().all(|&item| item != 0)
    };

    if let Some((_, member)) = find(KEY_ORDER) {
        rules.vary_on_key_order = match member.kind {
            MemberKind::True => false,
            MemberKind::False => true,
            _ => return Err(DictionaryStatus::NonBooleanKeyOrder),
        };
    }

    if let Some((index, member)) = find(PARAMS) {
        match member.kind {
            MemberKind::True => rules.vary_by_default = false,
            MemberKind::False => {}
            _ if is_string_list(member) => rules.affected_member = index,
            _ => return Err(DictionaryStatus::ParamsNotStringList),
        }
    }

    if let Some((index, member)) = find(EXCEPT) {
        if rules.vary_by_default {
            return Err(DictionaryStatus::ExceptWithoutTrueParams);
        }
        if !is_string_list(member) {
            return Err(DictionaryStatus::ExceptNotStringList);
        }
        rules.affected_member = index;
    }

    let empty_affected_list = members
        .get(rules.affected_member)
        .is_none_or(|member| member.list_begin == member.list_end);
    if empty_affected_list && rules.vary_by_default && rules.vary_on_key_order {
        return Err(DictionaryStatus::DefaultValue);
    }
    Ok(())
}

fn base_url(spec: &[u8]) -> &[u8] {
    // Match the existing split on the first query or fragment delimiter in the
    // canonical spec, even for schemes other than HTTP(S).
    spec.split(|&byte| matches!(byte, b'?' | b'#')).next().unwrap_or(spec)
}

fn same_base_url(left: &[u8], right: &[u8]) -> bool {
    base_url(left) == base_url(right)
}

fn retained_indices(
    query: &[QueryParam<'_>],
    affected: &[Bytes<'_>],
    vary_by_default: bool,
    vary_on_key_order: bool,
) -> Vec<usize> {
    // The native flat_set supplies names sorted in byte order.
    let mut indices: Vec<_> = query
        .iter()
        .enumerate()
        .filter_map(|(index, param)| {
            let is_affected = affected.binary_search_by(|name| name.data.cmp(param.key)).is_ok();
            (is_affected != vary_by_default).then_some(index)
        })
        .collect();
    if !vary_on_key_order {
        // Sorting is stable so that duplicate keys retain their original order.
        indices.sort_by(|&left, &right| query[left].key.cmp(query[right].key));
    }
    indices
}

fn compare_queries(
    left: &[QueryParam<'_>],
    right: &[QueryParam<'_>],
    affected: &[Bytes<'_>],
    vary_by_default: bool,
    vary_on_key_order: bool,
) -> QueryComparison {
    let left_order = retained_indices(left, affected, vary_by_default, vary_on_key_order);
    let right_order = retained_indices(right, affected, vary_by_default, vary_on_key_order);
    let mut comparison = QueryComparison {
        same_keys: left_order.len() == right_order.len(),
        values_to_compare: Vec::new(),
    };
    if comparison.same_keys {
        for (left_index, right_index) in left_order.into_iter().zip(right_order) {
            let a = &left[left_index];
            let b = &right[right_index];
            if a.key != b.key {
                comparison.same_keys = false;
                break;
            }
            // Only unequal escaped values need the native decoding comparator.
            if a.escaped_value != b.escaped_value {
                comparison
                    .values_to_compare
                    .push(ValuePair { left: left_index, right: right_index });
            }
        }
    }
    comparison
}

fn append_query_component(output: &mut Vec<u8>, component: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &byte in component {
        if matches!(byte, b'&' | b'=' | b'%' | b'+' | b'#' | 0) {
            output.extend_from_slice(&[b'%', HEX[(byte >> 4) as usize], HEX[(byte & 15) as usize]]);
        } else {
            output.push(byte);
        }
    }
}

fn serialize_query(
    query: &[QueryParam<'_>],
    decoded_values: &[Bytes<'_>],
    order: &[usize],
) -> Vec<u8> {
    let mut output = Vec::new();
    for (&index, value) in order.iter().zip(decoded_values) {
        if !output.is_empty() {
            output.push(b'&');
        }
        append_query_component(&mut output, query[index].key);
        output.push(b'=');
        append_query_component(&mut output, value.data);
    }
    output
}
