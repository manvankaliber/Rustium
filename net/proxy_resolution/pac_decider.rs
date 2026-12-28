// Copyright 2026 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#[cxx::bridge(namespace = "net::pac_decider")]
mod ffi {
    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum Source {
        None,
        WpadDhcp,
        WpadDns,
        Custom,
    }

    #[repr(u8)]
    #[derive(Debug, PartialEq, Eq)]
    enum Step {
        Idle,
        Wait,
        QuickCheck,
        Fetch,
        Fallback,
        UseFetched,
        UseCustomUrl,
        UseAutoDetect,
        ReturnError,
        RejectScript,
    }

    struct DecisionInput {
        auto_detect: bool,
        has_custom_url: bool,
        fetch_bytes: bool,
        quick_check_enabled: bool,
        succeeded: bool,
    }

    struct Decision {
        step: Step,
        source: Source,
    }

    extern "Rust" {
        fn decide(
            completed: Step,
            source_index: usize,
            input: DecisionInput,
            script: &[u8],
        ) -> Decision;
    }
}

use ffi::{Decision, DecisionInput, Source, Step};

fn source_at(input: &DecisionInput, index: usize) -> Source {
    [Source::WpadDhcp, Source::WpadDns, Source::Custom]
        .into_iter()
        .filter(
            |&source| {
                if source == Source::Custom {
                    input.has_custom_url
                } else {
                    input.auto_detect
                }
            },
        )
        .nth(index)
        .unwrap_or(Source::None)
}

fn start_source(source: Source, input: &DecisionInput) -> Step {
    if source == Source::WpadDns && input.quick_check_enabled {
        Step::QuickCheck
    } else {
        after_quick_check(source, input)
    }
}

fn after_quick_check(source: Source, input: &DecisionInput) -> Step {
    if input.fetch_bytes {
        Step::Fetch
    } else if source == Source::Custom {
        Step::UseCustomUrl
    } else {
        Step::UseAutoDetect
    }
}

// Match the old u16string::find heuristic on code-unit boundaries. Reading
// native-endian bytes preserves NULs and unpaired surrogates without decoding.
fn looks_like_pac_script(script: &[u8]) -> bool {
    const MARKER: &[u8] = b"FindProxyForURL";
    script.windows(MARKER.len() * 2).step_by(2).any(|window| {
        window
            .chunks_exact(2)
            .zip(MARKER)
            .all(|(unit, &ascii)| unit == u16::from(ascii).to_ne_bytes())
    })
}

// The native caller completes or skips an operation before advancing. The
// same transition handles immediate results and results from callbacks.
fn decide(completed: Step, source_index: usize, input: DecisionInput, script: &[u8]) -> Decision {
    let source = source_at(&input, source_index);
    if source == Source::None {
        return Decision { step: Step::RejectScript, source };
    }

    let mut step = match completed {
        Step::Idle => Step::Wait,
        Step::Wait | Step::Fallback => start_source(source, &input),
        Step::QuickCheck if input.succeeded => after_quick_check(source, &input),
        Step::Fetch if input.succeeded => {
            if looks_like_pac_script(script) {
                Step::UseFetched
            } else {
                Step::RejectScript
            }
        }
        Step::QuickCheck | Step::Fetch => Step::ReturnError,
        _ => unreachable!("only native operations can complete"),
    };

    if (step == Step::ReturnError || step == Step::RejectScript)
        && source_at(&input, source_index + 1) != Source::None
    {
        // The native caller logs the fallback before starting the next source.
        step = Step::Fallback;
    }

    Decision { step, source }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_walk_dhcp_dns_and_custom_in_order() {
        let decide = |completed, index, succeeded, fetch_bytes| {
            super::decide(
                completed,
                index,
                DecisionInput {
                    auto_detect: true,
                    has_custom_url: true,
                    fetch_bytes,
                    quick_check_enabled: true,
                    succeeded,
                },
                &[],
            )
        };
        assert_eq!(decide(Step::Idle, 0, true, true).step, Step::Wait);
        let dhcp = decide(Step::Wait, 0, true, true);
        assert_eq!((dhcp.source, dhcp.step), (Source::WpadDhcp, Step::Fetch));
        assert_eq!(decide(Step::Fetch, 0, true, true).step, Step::Fallback);
        let dns = decide(Step::Fallback, 1, true, true);
        assert_eq!((dns.source, dns.step), (Source::WpadDns, Step::QuickCheck));
        assert_eq!(decide(Step::QuickCheck, 1, false, true).step, Step::Fallback);
        let custom = decide(Step::Fallback, 2, true, false);
        assert_eq!((custom.source, custom.step), (Source::Custom, Step::UseCustomUrl),);
        assert_eq!(decide(Step::Fetch, 2, false, true).step, Step::ReturnError);
        assert_eq!(decide(Step::Fetch, 2, true, true).step, Step::RejectScript);
    }

    #[test]
    fn only_a_case_sensitive_utf16_substring_passes_verification() {
        let encode =
            |text: &str| text.encode_utf16().flat_map(u16::to_ne_bytes).collect::<Vec<_>>();
        let marker = encode("FindProxyForURL");
        let mut script = vec![0, 0];
        script.extend_from_slice(&0xd800u16.to_ne_bytes());
        script.extend_from_slice(&marker);
        let accepted = decide(
            Step::Fetch,
            0,
            DecisionInput {
                auto_detect: false,
                has_custom_url: true,
                fetch_bytes: true,
                quick_check_enabled: true,
                succeeded: true,
            },
            &script,
        );
        assert_eq!((accepted.source, accepted.step), (Source::Custom, Step::UseFetched),);
        assert!(!looks_like_pac_script(&encode("findProxyForURL")));
        assert!(!looks_like_pac_script(&encode("FindProxyForUR")));

        let mut unaligned = vec![0];
        unaligned.extend_from_slice(&marker);
        unaligned.push(0);
        assert!(!looks_like_pac_script(&unaligned));
    }
}
