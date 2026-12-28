// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// NB: Modelled after Mozilla's code (originally written by Pamela Greene,
// later modified by others), but almost entirely rewritten for Chrome.
//   (netwerk/dns/src/nsEffectiveTLDService.cpp)
/* ***** BEGIN LICENSE BLOCK *****
 * Version: MPL 1.1/GPL 2.0/LGPL 2.1
 *
 * The contents of this file are subject to the Mozilla Public License Version
 * 1.1 (the "License"); you may not use this file except in compliance with
 * the License. You may obtain a copy of the License at
 * http://www.mozilla.org/MPL/
 *
 * Software distributed under the License is distributed on an "AS IS" basis,
 * WITHOUT WARRANTY OF ANY KIND, either express or implied. See the License
 * for the specific language governing rights and limitations under the
 * License.
 *
 * The Original Code is Mozilla Effective-TLD Service
 *
 * The Initial Developer of the Original Code is
 * Google Inc.
 * Portions created by the Initial Developer are Copyright (C) 2006
 * the Initial Developer. All Rights Reserved.
 *
 * Contributor(s):
 *   Pamela Greene <pamg.bugs@gmail.com> (original author)
 *   Daniel Witte <dwitte@stanford.edu>
 *
 * Alternatively, the contents of this file may be used under the terms of
 * either the GNU General Public License Version 2 or later (the "GPL"), or
 * the GNU Lesser General Public License Version 2.1 or later (the "LGPL"),
 * in which case the provisions of the GPL or the LGPL are applicable instead
 * of those above. If you wish to allow use of your version of this file only
 * under the terms of either the GPL or the LGPL, and not to allow others to
 * use your version of this file under the terms of the MPL, indicate your
 * decision by deleting the provisions above and replace them with the notice
 * and other provisions required by the GPL or the LGPL. If you do not delete
 * the provisions above, a recipient may use your version of this file under
 * the terms of any one of the MPL, the GPL or the LGPL.
 *
 * ***** END LICENSE BLOCK ***** */

#[cxx::bridge(namespace = "net::registry_policy")]
mod ffi {
    struct HostRange {
        begin: usize,
        end: usize,
    }

    // A zero length denotes a missing match. The DAFSA only matches nonempty
    // suffixes.
    struct SuffixRule {
        length: usize,
        wildcard: bool,
        exception: bool,
    }

    struct RegistryBoundary {
        has_suffix: bool,
        begin: usize,
        length: usize,
        is_registry_identifier: bool,
    }

    enum HostComparison {
        Different,
        Equal,
        CompareDomains,
    }

    extern "Rust" {
        fn trim_host(host: &[u8]) -> HostRange;
        fn registry_boundary(
            trimmed_host: &[u8],
            trailing_dot_length: usize,
            rule: SuffixRule,
            include_unknown: bool,
        ) -> RegistryBoundary;
        fn domain_start(host: &[u8], registry_length: usize) -> usize;
        fn compare_hosts(host1: &[u8], host2: &[u8]) -> HostComparison;
        fn same_domain(domain1: &[u8], domain2: &[u8]) -> bool;
    }
}

fn trim_host(host: &[u8]) -> ffi::HostRange {
    let Some(begin) = host.iter().position(|&byte| byte != b'.') else {
        return ffi::HostRange { begin: host.len(), end: host.len() };
    };
    let end = host.len() - host.ends_with(b".") as usize;
    ffi::HostRange { begin, end }
}

fn registry_boundary(
    trimmed_host: &[u8],
    trailing_dot_length: usize,
    rule: ffi::SuffixRule,
    include_unknown: bool,
) -> ffi::RegistryBoundary {
    let no_suffix = |is_registry_identifier| ffi::RegistryBoundary {
        has_suffix: false,
        begin: 0,
        length: 0,
        is_registry_identifier,
    };
    let registry_start = if rule.length == 0 {
        if include_unknown {
            trimmed_host.iter().rposition(|&byte| byte == b'.').map(|dot| dot + 1)
        } else {
            None
        }
    } else {
        let start =
            trimmed_host.len().checked_sub(rule.length).expect("suffix is longer than its host");
        // A selected wildcard takes precedence if the match has both tags.
        if rule.wildcard {
            if start == 0 {
                return no_suffix(true);
            }
            assert!(start >= 2);
            assert_eq!(trimmed_host[start - 1], b'.');
            let Some(dot) = trimmed_host[..start - 1].iter().rposition(|&byte| byte == b'.') else {
                return no_suffix(true);
            };
            Some(dot + 1)
        } else if rule.exception {
            // An exception removes its first label. A single-label exception
            // would require a bare wildcard rule, which is invalid.
            // TODO(crbug.com/40406311): This assumes that the wildcard rule's
            // parent is also listed in the Public Suffix List.
            let dot = trimmed_host[start..]
                .iter()
                .position(|&byte| byte == b'.')
                .expect("invalid single-label exception rule");
            Some(start + dot + 1)
        } else if start == 0 {
            return no_suffix(true);
        } else {
            Some(start)
        }
    };

    // Restore the trailing dot only when the trimmed host has a registry.
    let Some(begin) = registry_start else {
        return no_suffix(false);
    };
    let length = trimmed_host.len() - begin;
    ffi::RegistryBoundary {
        has_suffix: true,
        begin,
        length: if length == 0 { 0 } else { length + trailing_dot_length },
        is_registry_identifier: false,
    }
}

fn domain_start(host: &[u8], registry_length: usize) -> usize {
    // Skip the separator and include the label immediately before it.
    assert!(
        host.len() >= 2 && registry_length <= host.len() - 2,
        "host does not have a label before the registry"
    );
    host[..host.len() - registry_length - 1]
        .iter()
        .rposition(|&byte| byte == b'.')
        .map_or(0, |dot| dot + 1)
}

fn compare_hosts(host1: &[u8], host2: &[u8]) -> ffi::HostComparison {
    if host1.is_empty() || host2.is_empty() {
        ffi::HostComparison::Different
    } else if host1 == host2 {
        ffi::HostComparison::Equal
    } else {
        ffi::HostComparison::CompareDomains
    }
}

fn same_domain(domain1: &[u8], domain2: &[u8]) -> bool {
    domain1 == domain2
}
