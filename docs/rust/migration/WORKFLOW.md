# Rustium workflow CLI

Use Python 3.11 or newer from the checkout root. The [entry point](../../../tools/rustium.py) keeps machine-specific records in the ignored `.scratch/rustium/` directory. Keep it local and outside reviews. The CLI uses the standard library except for source parsing. In a separate tooling environment, install the pinned parsers once for preflight, parity, progress and the workflow tests.

```powershell
python -m pip install -r tools/rustium_workflow/requirements.txt
python -B tools/rustium.py --help
python -B tools/rustium.py resume
python -B tools/rustium.py inspect quic dns
```

Global options go before the command. Use `--root PATH` to point the tools at another checkout. Use `--no-record` for read-only inspection without history or cache writes. Use `--json` for structured output and `--limit N` to control excerpts. Check the exit code. Zero means the requested operation succeeded, 1 means drift, findings or a failed run and 2 means invalid inputs or an operational error.

## Resume and assign

With no checkpoint, resume reports Git state for manual reconciliation. Resolve drift and confirm jobs, reservations, owners and the native gate before continuing. To record a handoff, run `checkpoint --out out/NetworkCI/EXISTING --status "source only, tests pending"` with the actual existing ordinary output. This saves the current scoped working hashes, untracked paths, branch, revision and GN arguments. A clean scope records the committed revision with no pending files. New edits then trigger drift on resume. Each save archives the previous checkpoint. Use `resume --checkpoint PATH` to check a different receipt.

Choose one worker per major system. Inspect provides changed files first, Rust implementations, tests, targets, dependencies, shared surfaces and earlier fixes. The full component list is available through `python -B tools/rustium_brief.py --system list`. Reconcile existing repository coordination and other sessions first. Local claims cover this checkout only.

```powershell
python -B tools/rustium.py assign alice dns --whole-system --path net/dns/new_policy.rs --dependency base --out .scratch/dns-input.json
python -B tools/rustium.py deliver .scratch/dns-input.json --source .scratch/proposals/dns --out .scratch/delivery-dns --tests "Prepared, execution deferred"
python -B tools/rustium.py integrate .scratch/delivery-dns
```

Assign before editing. The assignment binds the original hashes and base commit. Freeze the original C++ and helper closure independently. Workers edit isolated proposals with checkout-relative paths. Include planned new files with repeated `--path` options. Without `--whole-system`, only explicit paths are claimed. GN files, shared HTTP utility code and cross-system changes require both `--path` and `--shared` for each path.

Deliver copies only changed files. Omitted proposal files remain untouched. Removal requires `deliver --delete PATH` and `integrate --allow-delete`. Supply all final bundle directories to a single integrate command. Review the diff, dependency obligations and shared interfaces. Add `--accept-shared` after shared review. Only `--apply` installs under the native and delivery locks. The installer rejects drift, staged destinations, overlaps and altered payloads. Identical destinations are skipped. A failed installation attempts rollback and preserves independent edits. Inspect `installations/RUN/receipt.json` and the saved originals after any interruption. Confirm the worker has stopped before `release alice`.

## Preflight and parity

```powershell
python -B tools/rustium.py preflight
python -B tools/rustium.py preflight --system dns --all --strict
python -B tools/rustium.py --json parity --system dns --base ORIGINAL_SHA --template .scratch/dns-map.json
python -B tools/rustium.py progress --system dns --base ORIGINAL_SHA --mapping .scratch/dns-map.json
```

Replace `ORIGINAL_SHA` with the frozen pre-port Git revision. The default is HEAD and covers the current uncommitted batch. Keep the same base across follow-ups. Scope work with repeated `--system` or `--path`. Preflight checks changed sources including untracked files, literal GN membership, module paths, duplicate definitions, CXX placement and signatures and test field references. Review warnings for macros, aliases, imported bindings, generated files and platform conditions. Strict preflight fails on warnings too. Static checks do not establish type correctness or behavior.

Parity reports recognized C++ functions and tests, Rust definitions and optional name matches. Edge tags flag cancellation, threading, reentry, lifetime, platform, error and boundary clues. Review unnamed branches, macro expansions, helpers and indirect effects against the originals. Record independent review and additional regression tests where clues are incomplete.

Edit the new mapping file using exact IDs from the JSON report. Keep its original revision and source fingerprint. Set `runs` to the successful build and test receipt IDs. For each original entry, populate the following fields.

- `rust` holds the corresponding Rust implementation IDs. For an original test, the test mapping supplies the Rust test ID.
- `tests` maps each test ID to an object such as `{"target":"net:dns_rust_unittests","case":"tests::cancels"}`. Use the exact executed case name.
- `edges` maps each flagged edge to covering test IDs from that entry.
- `ownership` is one of `candidate`, `bridge`, `rust` or `retired`. Put the independent review reference and outstanding caveats in `review`.

Changes to the fingerprint make mappings stale. Generate a fresh template and reconcile prior decisions. Keep old evidence. Compiled and executed counts apply to the mapped test targets and named cases. Retirement requires removal of the original definition, reviewed ownership, mapped tests, coverage of flagged edges, intact logs and successful linked runs for the same source. Progress reports new C++ signatures separately. Strict parity or progress fails on unresolved obligations, unrecognized mappings, parser findings or new C++ signatures. Platform, production ownership, benchmark and full cutover decisions remain subject to [Operations](OPERATING.md).

## Plan, build and run

```powershell
python -B tools/rustium.py plan --system dns
python -B tools/rustium.py --json build --all --out out/NetworkCI/EXISTING --quic-out out/NetworkCI/EXISTING_QUIC
python -B tools/rustium.py test --built BUILD_ID
```

All examples above are previews. Wait for the user's execution boundary. For local feedback the lead adds `--execute` to build first, then to test after a successful build. Native execution is limited to the designated Windows laptop. Keep [reviewed CI and fresh qualification](CI-RUNNER.md) separate. Never use an existing checkout while a different job owns it.

The ordinary output defaults to the checkpoint. Supply separate `--quic-out` and `--reference-out` when needed. The planner uses changed paths, literal GN dependencies, configured consumers, unit targets and the optional CI inventory. `--all` includes configured tests and workloads. Review pending labels and unresolved paths. Use repeated `--target net:NAME` to select explicit targets or a failing subset. Keep deferred campaigns off.

Each compatible group uses one Ninja invocation with automatic graph regeneration, 4 to 8 jobs and one link. The runner checks the existing cache, locks, source and toolchain identity, records full logs, and checks executable hashes before testing. Review counts, skips, excluded platforms and missing suites. A local pass covers only the selected inputs and cases. Missing CI inventory means inventory-specific workloads need separate review. Receipts live in `runs/ID/result.json`.

## Repairs and costs

```powershell
python -B tools/rustium.py diagnose PATH_TO_RAW_LOG
python -B tools/rustium.py remember dns --pattern E0308 --fix "Align the bridge parameter types" --evidence PATH_TO_VERIFICATION
python -B tools/rustium.py lookup E0308 --system dns
python -B tools/rustium.py metrics
```

Diagnose groups repeated diagnostics by system, code and message. Inspect raw logs for causality and full context. Save only verified repairs. Matching fixes with intact evidence are shown in diagnostics. Inspect and lookup mark changed evidence. Keep credentials and unrelated output out of saved notes.

Metrics tracks CLI duration, briefing cost, instrumented source reads, repeated requests and content reads, parser cache hits, Ninja steps, compilation lines and rebuilt outputs in the Ninja log. One compilation can produce several outputs. Repetition may be intentional. Use `usage --help` to report measured token, startup, file-read, command and remaining quota values from outside the CLI. Enter increments once and use `cx limits` to check quota freshness. Unavailable provider data stays unknown. No session transcripts are read.

## Workflow tests

From `tools/` run `python -B -m unittest rustium_workflow.test_workflow`. Tests use disposable Git fixtures and simulated native commands. They do not compile Rustium or establish migration acceptance.
