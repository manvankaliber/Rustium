// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Basic and Digest challenge handling and authorization field construction.
//! Challenges are byte strings, not necessarily UTF-8. Digest A1 uses the wire
//! realm. The userhash directive instead uses the normalized identity realm.

use super::http_fields::{append_quoted, next_value, visit_parameters};
use base64::prelude::{Engine as _, BASE64_STANDARD};

#[cxx::bridge(namespace = "net::http_auth_params")]
mod ffi {
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum Algorithm {
        Unspecified,
        Md5,
        Md5Sess,
        Sha256,
        Sha256Sess,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum ChallengeResponse {
        Invalid,
        Stale,
        DifferentRealm,
        Reject,
    }

    struct Realm {
        bytes: Vec<u8>,
    }
    struct Basic {
        valid: bool,
        realms: Vec<Realm>,
    }
    struct Digest {
        valid: bool,
        skipped_properties: usize,
        unsupported_algorithm: bool,
        realms: Vec<Realm>,
        nonce: Vec<u8>,
        domain: Vec<u8>,
        opaque: Vec<u8>,
        stale: bool,
        algorithm: Algorithm,
        auth: bool,
        userhash: bool,
    }

    struct DigestRequest<'a> {
        algorithm: Algorithm,
        auth: bool,
        userhash: bool,
        nonce_count: i32,
        username: &'a [u8],
        password: &'a [u8],
        realm: &'a [u8],
        original_realm: &'a [u8],
        nonce: &'a [u8],
        opaque: &'a [u8],
        method: &'a [u8],
        path: &'a [u8],
        cnonce: &'a [u8],
    }

    // SAFETY: BoringSSL consumes each input synchronously and writes at most
    // EVP_MAX_MD_SIZE bytes to the exclusive output. No address is retained.
    unsafe extern "C++" {
        include!("net/http/http_auth_digest_provider.h");
        fn digest_raw(sha256: bool, bytes: &[u8], tail: &[u8], digest: &mut [u8; 64]) -> u32;
    }
    extern "Rust" {
        fn parse_basic(params: &[u8]) -> Basic;
        fn basic_credentials(username: &[u8], password: &[u8]) -> String;
        fn parse_digest(scheme: &[u8], params: &[u8], previous_userhash: bool) -> Digest;
        fn another_digest(scheme: &[u8], params: &[u8], old_realm: &[u8]) -> ChallengeResponse;
        fn digest_uses_connect(proxy: bool, scheme: &[u8]) -> bool;
        fn digest_credentials(request: &DigestRequest) -> Vec<u8>;
    }
}

use ffi::{Algorithm, Basic, ChallengeResponse, Digest, DigestRequest, Realm};

fn parse_basic(params: &[u8]) -> Basic {
    let mut realms = Vec::new();
    let valid = visit_parameters(params, |name, value| {
        if name.eq_ignore_ascii_case(b"realm") {
            // Validate every conversion in order, even when a later realm
            // would replace an earlier one.
            realms.push(Realm { bytes: value.to_vec() });
        }
        true
    });
    Basic { valid, realms }
}

fn basic_credentials(username: &[u8], password: &[u8]) -> String {
    let mut result = String::from("Basic ");
    BASE64_STANDARD.encode_string([username, b":", password].concat(), &mut result);
    result
}

fn has_auth(value: &[u8]) -> bool {
    let mut cursor = 0;
    while let Some(range) = next_value(value, b',', true, &mut cursor) {
        if value[range].eq_ignore_ascii_case(b"auth") {
            return true;
        }
    }
    false
}

impl Algorithm {
    fn name(self) -> &'static [u8] {
        match self {
            Algorithm::Md5 => b"MD5",
            Algorithm::Md5Sess => b"MD5-sess",
            Algorithm::Sha256 => b"SHA-256",
            Algorithm::Sha256Sess => b"SHA-256-sess",
            _ => b"",
        }
    }

    fn from_name(name: &[u8]) -> Option<Self> {
        [Self::Md5, Self::Md5Sess, Self::Sha256, Self::Sha256Sess]
            .into_iter()
            .find(|a| name.eq_ignore_ascii_case(a.name()))
    }
}

fn parse_digest(scheme: &[u8], params: &[u8], previous_userhash: bool) -> Digest {
    let mut result = Digest {
        valid: false,
        realms: Vec::new(),
        nonce: Vec::new(),
        domain: Vec::new(),
        skipped_properties: 0,
        unsupported_algorithm: false,
        opaque: Vec::new(),
        stale: false,
        algorithm: Algorithm::Unspecified,
        auth: false,
        userhash: previous_userhash,
    };
    if scheme != b"digest" {
        return result;
    }
    let valid = visit_parameters(params, |name, value| {
        if name.eq_ignore_ascii_case(b"realm") {
            result.realms.push(Realm { bytes: value.to_vec() });
        } else if name.eq_ignore_ascii_case(b"nonce") {
            result.nonce = value.to_vec();
        } else if name.eq_ignore_ascii_case(b"domain") {
            result.domain = value.to_vec();
        } else if name.eq_ignore_ascii_case(b"opaque") {
            result.opaque = value.to_vec();
        } else if name.eq_ignore_ascii_case(b"stale") {
            result.stale = value.eq_ignore_ascii_case(b"true");
        } else if name.eq_ignore_ascii_case(b"algorithm") {
            let Some(algorithm) = Algorithm::from_name(value) else {
                result.unsupported_algorithm = true;
                return false;
            };
            result.algorithm = algorithm;
        } else if name.eq_ignore_ascii_case(b"userhash") {
            result.userhash = value.eq_ignore_ascii_case(b"true");
        } else if name.eq_ignore_ascii_case(b"qop") {
            // A later qop replaces the entire previous list. auth-int alone
            // retains the historical no-qop behavior.
            result.auth = has_auth(value);
        } else {
            result.skipped_properties += 1;
        }
        true
    });
    result.valid = valid && !result.nonce.is_empty();
    result
}

fn another_digest(scheme: &[u8], params: &[u8], old_realm: &[u8]) -> ChallengeResponse {
    if scheme != b"digest" {
        return ChallengeResponse::Invalid;
    }
    let mut same_realm = old_realm.is_empty();
    let mut stale = false;
    // The second round inspects only the valid prefix. The first stale=true
    // wins even if a later parameter is malformed or repeats stale=false.
    visit_parameters(params, |name, value| {
        if name.eq_ignore_ascii_case(b"realm") {
            same_realm = value == old_realm;
        } else if name.eq_ignore_ascii_case(b"stale") && value.eq_ignore_ascii_case(b"true") {
            stale = true;
            return false;
        }
        true
    });
    if stale {
        ChallengeResponse::Stale
    } else if same_realm {
        ChallengeResponse::Reject
    } else {
        ChallengeResponse::DifferentRealm
    }
}

fn digest_uses_connect(proxy: bool, scheme: &[u8]) -> bool {
    proxy && matches!(scheme, b"https" | b"ws" | b"wss")
}

fn digest_hex(sha256: bool, bytes: &[u8], tail: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut digest = [0; 64];
    let length = ffi::digest_raw(sha256, bytes, tail, &mut digest) as usize;
    assert_eq!(length, if sha256 { 32 } else { 16 });
    let mut result = String::with_capacity(length * 2);
    for &byte in &digest[..length] {
        result.push(char::from(HEX[usize::from(byte >> 4)]));
        result.push(char::from(HEX[usize::from(byte & 15)]));
    }
    result
}

fn digest_credentials(r: &DigestRequest<'_>) -> Vec<u8> {
    let sha256 = matches!(r.algorithm, Algorithm::Sha256 | Algorithm::Sha256Sess);
    let hash = |parts: &[&[u8]]| digest_hex(sha256, &parts.concat(), &[]);
    let nc = format!("{:08x}", r.nonce_count as u32);
    let userhash = r.userhash.then(|| hash(&[r.username, b":", r.realm]));
    let username = userhash.as_ref().map_or(r.username, |s| s.as_bytes());

    let a1_prefix = [r.username, b":", r.original_realm, b":"].concat();
    let mut ha1 = digest_hex(sha256, &a1_prefix, r.password);
    if matches!(r.algorithm, Algorithm::Md5Sess | Algorithm::Sha256Sess) {
        ha1 = hash(&[ha1.as_bytes(), b":", r.nonce, b":", r.cnonce]);
    }
    let ha2 = hash(&[r.method, b":", r.path]);
    let response = if r.auth {
        hash(&[
            ha1.as_bytes(),
            b":",
            r.nonce,
            b":",
            nc.as_bytes(),
            b":",
            r.cnonce,
            b":auth:",
            ha2.as_bytes(),
        ])
    } else {
        hash(&[ha1.as_bytes(), b":", r.nonce, b":", ha2.as_bytes()])
    };

    let mut out = b"Digest username=".to_vec();
    append_quoted(&mut out, username);
    for (name, value) in
        [(b", realm=".as_slice(), r.original_realm), (b", nonce=", r.nonce), (b", uri=", r.path)]
    {
        out.extend_from_slice(name);
        append_quoted(&mut out, value);
    }
    if r.algorithm != Algorithm::Unspecified {
        out.extend_from_slice(b", algorithm=");
        out.extend_from_slice(r.algorithm.name());
    }
    out.extend_from_slice(b", response=");
    append_quoted(&mut out, response.as_bytes());
    if !r.opaque.is_empty() {
        out.extend_from_slice(b", opaque=");
        append_quoted(&mut out, r.opaque);
    }
    if r.auth {
        out.extend_from_slice(b", qop=auth, nc=");
        out.extend_from_slice(nc.as_bytes());
        out.extend_from_slice(b", cnonce=");
        append_quoted(&mut out, r.cnonce);
    }
    if r.userhash {
        out.extend_from_slice(b", userhash=true");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_accepts_missing_realm_and_visits_repeated_realms_in_order() {
        let empty = parse_basic(b"");
        assert!(empty.valid && empty.realms.is_empty());
        let parsed = parse_basic(b"realm=one,, REalm=\"two\\\",\\x\",ext=y");
        assert!(parsed.valid);
        assert_eq!(parsed.realms[0].bytes, b"one");
        assert_eq!(parsed.realms[1].bytes, b"two\",x");
        assert!(!parse_basic(b"realm=x,missing").valid);
        assert_eq!(basic_credentials(b"", b""), "Basic Og==");
        assert_eq!(basic_credentials(b"foo", b"bar"), "Basic Zm9vOmJhcg==");
    }

    #[test]
    fn digest_last_wins_except_invalid_algorithm_or_malformed_syntax() {
        let d = parse_digest(b"digest", b"realm=\xff,nonce=first,nonce=\"n,2\",qop=\"auth-int,AUTH\",algorithm=shA-256-SeSS,userhash=TRUE,stale=true", false);
        assert!(d.valid && d.stale && d.userhash && d.auth);
        assert_eq!(d.algorithm, Algorithm::Sha256Sess);
        assert_eq!(d.nonce, b"n,2");
        assert_eq!(d.realms[0].bytes, b"\xff");
        for bad in [
            b"nonce=a,nonce=\"\"".as_slice(),
            b"nonce=n,broken",
            b"nonce=a,algorithm=unknown,algorithm=md5",
            b"realm=test",
        ] {
            assert!(!parse_digest(b"digest", bad, false).valid);
        }
        let d = parse_digest(b"digest", b"nonce=x,qop=auth,qop=auth-int,userhash=false", true);
        assert!(d.valid && !d.auth && !d.userhash);
        assert!(!parse_digest(b"basic", b"nonce=x", false).valid);
    }

    #[test]
    fn second_round_never_replaces_the_original_realm() {
        use ChallengeResponse as Result;
        for (params, expected) in [
            (b"stale=True,broken".as_slice(), Result::Stale),
            (b"realm=old,broken,stale=true", Result::Reject),
            (b"realm=old,realm=new", Result::DifferentRealm),
            (b"realm=old,stale=1", Result::Reject),
            (b"", Result::DifferentRealm),
        ] {
            assert_eq!(another_digest(b"digest", params, b"old"), expected);
        }
        assert_eq!(another_digest(b"basic", b"stale=true", b""), Result::Invalid);
    }

    #[test]
    fn request_target_selection_distinguishes_proxy_tunnels() {
        for scheme in [b"ws".as_slice(), b"wss", b"https"] {
            assert!(digest_uses_connect(true, scheme));
            assert!(!digest_uses_connect(false, scheme));
        }
        assert!(!digest_uses_connect(true, b"http"));
    }

    #[test]
    fn matches_fixed_nonce_reference_credentials() {
        let request = DigestRequest {
            algorithm: Algorithm::Unspecified,
            auth: true,
            userhash: false,
            nonce_count: 1,
            username: b"foo",
            password: b"bar",
            realm: b"DRealm1",
            original_realm: b"DRealm1",
            nonce: b"claGgoRXBAA=7583377687842fdb7b56ba0555d175baa0b800e3",
            opaque: b"",
            method: b"GET",
            path: b"/test/drealm1",
            cnonce: b"082c875dcb2ca740",
        };
        assert_eq!(digest_credentials(&request),
            br#"Digest username="foo", realm="DRealm1", nonce="claGgoRXBAA=7583377687842fdb7b56ba0555d175baa0b800e3", uri="/test/drealm1", response="bcfaa62f1186a31ff1b474a19a17cf57", qop=auth, nc=00000001, cnonce="082c875dcb2ca740""#);
    }
}
