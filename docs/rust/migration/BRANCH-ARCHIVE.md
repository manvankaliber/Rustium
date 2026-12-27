# Network branch archive, 2026-12-27

The active branch is `rust/network-ci-integration-20261117`. The archive retains 68 original tips under `archive/2026-12-27/rust/`. Every tag was read back from GitHub and matched to its full commit ID before branch removal. The three desktop archive branches and the Chromium mirror are separate.

## Recovery

Append the complete old branch name to `archive/2026-12-27/`. For example, inspect the queue traces without changing the configured checkout.

```sh
git fetch --no-tags origin tag archive/2026-12-27/rust/transport-request-queue-trace-validation-20261122
git ls-tree -r --name-only archive/2026-12-27/rust/transport-request-queue-trace-validation-20261122 -- docs/rust/migration/drafts/net-connection-transport-request-order/trace-validation-295159ef
```

Use `git show TAG:PATH` to inspect one file. Use `git branch worker/recovery-NAME TAG` to recover a local tip without switching the working tree. For a new delivery, start from the current integration revision and port the relevant changes there. Keep the original tags intact.

## Findings

36 tips were already ancestors of `f01a8aa4fb83`. Of the 32 other tips below, five were ancestors of another archived development tip. The differing path counts compare each branch's changes since its common ancestor against that integration revision. Shared paths occur in several branches. For the unrelated bundle transport history the comparison starts at its first commit.

Only six differing paths were directly under `net/`. The SPDY session changes differ only in whitespace. The other five are the idle socket policy, its C++ adapter and header, and two test files. The integration branch uses candidate selection in place of the older four-step interface. It keeps the newest used socket or falls back to the oldest remaining usable socket. Both older test suites retain all their named cases in the integration revision. A source comparison does not prove runtime parity.

The highest-value separate validation material is under `docs/rust/migration/drafts/`. Retrieve the retained queue trace, allocation probe and matching inputs together before comparing a later implementation. The reference wiring, auth teardown, bot skips and compile repair proposals depend on older inputs. Recheck those inputs before reuse. Non-Network drafts remain available under their own tags. Historical coordination state, CI input hashes, desktop settings and transferred Git bundles remain archived.

| Original branch | Tip | Differing paths | Material retained |
| --- | --- | ---: | --- |
| `rust/blink-css-tokens-20261117` | 66d2bbe9bc55 | 157 | Tokenizer and numeric oracles, original token, URL, escape and Unicode cases. |
| `rust/blink-text-boundaries-20261117` | 0d89e8f35fdc | 452 | Line-breaking tables and text boundary logic. |
| `rust/connection-transport-idle-20261119` | e94513cabc66 | 1447 | Superseded four-phase selection bridge and socket tests. Compare before reusing. |
| `rust/connection-transport-request-assignment-20261121` | b4435e701df2 | 1512 | Job assignment proposal and linkage patches. |
| `rust/connection-transport-request-order-20261121` | cfc7132c5906 | 1603 | Retained queue implementation, independent trace and allocation comparisons. |
| `rust/connection-transport-scheduling-20261121` | 157c435f186f | 1477 | Scheduling policy prototypes and native comparisons. |
| `rust/foundation-strings-20261117` | 62f30a362c8f | 70 | String splitting behavior and policy cases. |
| `rust/foundation-strings-bridge-20261117` | ccb6abc3188c | 256 | String split adapter, policy, helper inputs and reference cases. |
| `rust/foundation-version-20261117` | 5e34605ceb2b | 96 | Version parsing and comparison cases. |
| `rust/foundation-version-bridge-20261117` | 295b0e3938da | 880 | Version bridge draft and native baseline. |
| `rust/local-resume-setup` | 4fadffffebb3 | 1442 | Historical coordination scripts and machine state. Keep local settings isolated. |
| `rust/media-ranges-20261117` | b836b77c499b | 116 | Range operations and boundary cases. |
| `rust/media-tests-intake-20261117` | 17f4320b8d81 | 117 | Range test intake and revised candidate. |
| `rust/net-auth-reference-parent-fixes-20261117` | c36d1aafb00e | 1147 | Auth observation teardown and non-Kerberos reference coverage. |
| `rust/net-auth-reference-review-20261117` | 1fd755aa78d2 | 1071 | Auth comparison scope and provider qualification review. |
| `rust/net-ci-source-review-20261117` | 4c8c55fa00f6 | 9 | CI source review versions, verification scripts and control results. |
| `rust/net-compile-integration-review-20261117` | c3c2e63afdf5 | 1227 | Integration review of earlier compile fixes. |
| `rust/net-connection-reference-independence-20261117` | adcbf06ce792 | 934 | Isolation of connection references, instrumentation and decoder exports. |
| `rust/net-current-abi-qualification-20261117` | 7009cb3c3c21 | 811 | ABI boundaries and consumer evidence for earlier inputs. |
| `rust/net-current-consumer-closure-20261117` | 3e676d6c3cb8 | 809 | Consumer inventory evidence for earlier inputs. |
| `rust/net-http2-baseline-20261117` | e9605f826dd3 | 268 | Original HTTP/2 session snapshots and independent binding comparisons. |
| `rust/net-native-build-throughput-20261117` | 0709518c3eed | 806 | Earlier native throughput investigation. |
| `rust/net-ordinary-compile-repair-20261117` | f00b0d0c0667 | 1166 | Ordinary compile fixes to compare only against matching diagnostics. |
| `rust/net-recover-report-20261117` | b11e6c48fc8d | 69 | PRE test membership and bot skip evidence. |
| `rust/net-reference-wiring-review-20261117` | 984d2f066384 | 1360 | Reference wiring alternatives and ownership review. |
| `rust/net-runtime-harness-final-20261117` | d7ecf0848b99 | 69 | Runtime discovery, skip accounting and harness patches. |
| `rust/network-ci-transport-20261117` | 95e829acd62b | 1 | Standalone transfer history of Git bundles, separate from the source graph. |
| `rust/storage-tests-intake-20261117` | e10556d86940 | 79 | Storage arithmetic and test intake. |
| `rust/storage-usage-20261117` | 0d8a3ae858cb | 72 | Storage usage logic and arithmetic oracle. |
| `rust/transport-request-queue-trace-validation-20261122` | 49412f30ff56 | 4 | Input manifest, original C++ trace, Rust trace and allocation probe. |
| `rust/ui-geometry-20261117` | c6eed292671e | 172 | Geometry conversions and test corpus. |
| `rust/v8-wasm-leb-20261117` | 383d36c166d0 | 235 | WebAssembly LEB parser and Rust tests. |
